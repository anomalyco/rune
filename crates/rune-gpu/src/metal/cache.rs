//! Pipeline caches (`Features::PIPELINE_CACHE`): an `MTLBinaryArchive` holding the GPU code of
//! the pipelines made with the cache. A pipeline the archive holds is made from it without
//! compiling for the GPU; one it lacks is compiled into it first and made from there, so a miss
//! compiles once. Metal still compiles each shader's MSL to AIR when the pipeline is made (the
//! system's shader cache usually answers that); the archive saves the compile from AIR to the
//! GPU's code, per pipeline.
//!
//! `PipelineCache::get_data` serializes the archive behind a header naming the GPU and the
//! macOS build (`RUNEMPC1`). Data for another GPU, OS build or format, or that Metal refuses,
//! starts an empty archive: stale data costs a compile, never an error.
//!
//! Callers with a persisted `.metalar` file on disk can pass a direct-file descriptor (`RUNEMPF1`)
//! so `MTLBinaryArchive` opens the on-disk URL directly without copying multi-MB archive bytes
//! through `/tmp` or retaining a duplicate `Vec<u8>` in RAM.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Weak};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSArray, NSError, NSProcessInfo, NSString, NSURL};
use objc2_metal::{MTLBinaryArchive, MTLBinaryArchiveDescriptor, MTLDevice, MTLPipelineOption};
use rune_core::sync::Mutex;
use wgpu::custom::PipelineCacheInterface;

use super::{Obj, send_sync};

/// Serialized bytes header: `[MAGIC | key(32) | raw_metalar]`.
const MAGIC: &[u8; 8] = b"RUNEMPC1";

/// Direct on-disk archive descriptor:
/// `[DIRECT_FILE_MAGIC | cache_id(8 LE) | has_file(1) | (if has_file == 1: key(32) | utf8 path)]`.
const DIRECT_FILE_MAGIC: &[u8; 8] = b"RUNEMPF1";

/// Zero-Metal-call probe returning the monotonic `added_count` of a tracked `RUNEMPF1` cache:
/// `[EPOCH_PROBE_MAGIC | cache_id(8 LE)]`.
const EPOCH_PROBE_MAGIC: &[u8; 8] = b"RUNEMPE1";

/// Live `added_count` counters for active `RUNEMPF1` caches (at most a few per process),
/// queried by `rune-render` to avoid dirtying disk caches on 100% `MTLBinaryArchive` hits.
static CACHE_EPOCHS: LazyLock<Mutex<Vec<(u64, Arc<AtomicU64>)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

fn register_epoch(cache_id: u64, counter: Arc<AtomicU64>) {
    if cache_id == 0 {
        return;
    }
    let mut table = CACHE_EPOCHS.lock();
    if let Some(slot) = table.iter_mut().find(|(id, _)| *id == cache_id) {
        slot.1 = counter;
    } else {
        table.push((cache_id, counter));
    }
}

fn lookup_epoch_counter(cache_id: u64) -> Option<Arc<AtomicU64>> {
    if cache_id == 0 {
        return None;
    }
    let table = CACHE_EPOCHS.lock();
    table
        .iter()
        .find(|(id, _)| *id == cache_id)
        .map(|(_, counter)| Arc::clone(counter))
}

fn unregister_epoch(cache_id: u64) {
    if cache_id == 0 {
        return;
    }
    CACHE_EPOCHS.lock().retain(|(id, _)| *id != cache_id);
}

#[derive(Debug)]
enum ArchiveBacking {
    /// Fresh in-memory archive with no backing file on disk.
    Memory,
    /// Temporary file written from `RUNEMPC1` bytes; unlinked on `Drop`.
    Temp(PathBuf),
    /// Persisted `.metalar` opened directly from disk (`RUNEMPF1`); never unlinked on `Drop`.
    Persistent(PathBuf),
}

impl ArchiveBacking {
    fn path(&self) -> Option<&Path> {
        match self {
            Self::Memory => None,
            Self::Temp(path) | Self::Persistent(path) => Some(path.as_path()),
        }
    }
}

/// Shared `MTLBinaryArchive` handle and mutation state, held weakly by `XrSpecializer` so lazy
/// wide-color `BGR10_XR` specializations hit the archive without pinning it past `give_back()`.
#[derive(Debug)]
pub(super) struct ArchiveInner {
    archive: Obj<dyn MTLBinaryArchive>,
    /// Serializes `MTLBinaryArchive` mutation (`add`) against `serializeToURL_error` without
    /// blocking post-serialize file reads and unlinks.
    archive_lock: Mutex<()>,
    /// Monotonic count of pipelines actually compiled on miss and added to `archive`.
    added_count: Arc<AtomicU64>,
}
send_sync!(ArchiveInner);

impl ArchiveInner {
    /// Builds a pipeline through `self.archive`. Returns `(pipeline, missed)` so callers can
    /// observe whether `FailOnBinaryArchiveMiss` missed and compiled fresh GPU code.
    pub(super) fn make<T>(
        &self,
        archives: impl FnOnce(&NSArray<ProtocolObject<dyn MTLBinaryArchive>>),
        add: impl FnOnce(&ProtocolObject<dyn MTLBinaryArchive>) -> bool,
        make: impl Fn(MTLPipelineOption) -> Result<T, Retained<NSError>>,
    ) -> Result<(T, bool), Retained<NSError>> {
        // Each miss returns an autoreleased NSError: drain them here, as a worker thread
        // building pipelines may never drain a pool of its own.
        objc2::rc::autoreleasepool(|_| {
            archives(&NSArray::from_retained_slice(std::slice::from_ref(&self.archive)));
            if let Ok(made) = make(MTLPipelineOption::FailOnBinaryArchiveMiss) {
                return Ok((made, false));
            }
            let made = make(MTLPipelineOption::empty())?;
            let _archive_guard = self.archive_lock.lock();
            if add(&self.archive) {
                self.added_count.fetch_add(1, Ordering::AcqRel);
            }
            Ok((made, true))
        })
    }
}

#[derive(Debug)]
pub(crate) struct PipelineCache {
    /// `None` if the device lacks physical Apple-family `MTLBinaryArchive` / non-empty
    /// `architecture.name` support (such as Intel/AMD or paravirtualized macOS GPUs), if Metal
    /// refused even an empty archive, or if this handle is an epoch probe.
    inner: Option<Arc<ArchiveInner>>,
    backing: ArchiveBacking,
    key: [u8; 32],
    /// Non-zero when registered in `CACHE_EPOCHS` for `RUNEMPF1` miss tracking.
    registry_id: u64,
    /// Present only on lightweight `RUNEMPE1` epoch probe handles; holds no Metal resources.
    probe_epoch: Option<Arc<AtomicU64>>,
    /// Pipelines the archive lacked, for tests.
    #[cfg(test)]
    pub(super) misses: AtomicU64,
}
send_sync!(PipelineCache);

/// The GPU and macOS build a cache's GPU code is for.
fn key(device: &ProtocolObject<dyn MTLDevice>) -> [u8; 32] {
    let os = NSProcessInfo::processInfo().operatingSystemVersionString();
    *rune_core::blake3::hash(format!("{}\n{os}", device.name()).as_bytes()).as_bytes()
}

/// A fresh temporary file path.
fn temp() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "rune-pipeline-cache-{}-{}.metalar",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn url(path: &Path) -> Option<Retained<NSURL>> {
    Some(NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?)))
}

/// Reads `path` directly behind `[MAGIC | key]` in a single pre-reserved buffer (including 1
/// spare byte for `read_to_end`'s final EOF probe), avoiding a second allocation or `.concat()`.
fn read_prefixed(path: &Path, key: &[u8; 32]) -> Option<Vec<u8>> {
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

/// Opens an `MTLBinaryArchive` directly from an existing file URL on disk.
fn load_from_path(device: &ProtocolObject<dyn MTLDevice>, path: &Path) -> Option<Obj<dyn MTLBinaryArchive>> {
    let url = url(path)?;
    let desc = MTLBinaryArchiveDescriptor::new();
    desc.setUrl(Some(&url));
    device.newBinaryArchiveWithDescriptor_error(&desc).ok()
}

/// An archive over `bytes`, through a temporary file; None if Metal refuses them.
fn load_temp(device: &ProtocolObject<dyn MTLDevice>, bytes: &[u8]) -> Option<(Obj<dyn MTLBinaryArchive>, PathBuf)> {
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

enum DirectFileSpec<'a> {
    Empty { cache_id: u64 },
    Path { cache_id: u64, expected_key: &'a [u8; 32], path: &'a Path },
}

fn parse_direct_file_spec(data: &[u8]) -> Option<DirectFileSpec<'_>> {
    let rest = data.strip_prefix(DIRECT_FILE_MAGIC.as_slice())?;
    if rest.len() < 9 {
        return None;
    }
    let cache_id = u64::from_le_bytes(rest[..8].try_into().ok()?);
    match rest[8] {
        0 if rest.len() == 9 => Some(DirectFileSpec::Empty { cache_id }),
        1 if rest.len() > 9 + 32 => {
            let expected_key: &[u8; 32] = rest[9..41].try_into().ok()?;
            let path_str = std::str::from_utf8(&rest[41..]).ok()?;
            if path_str.is_empty() || path_str.contains('\0') {
                return None;
            }
            Some(DirectFileSpec::Path {
                cache_id,
                expected_key,
                path: Path::new(path_str),
            })
        }
        _ => None,
    }
}

fn parse_epoch_probe(data: &[u8]) -> Option<u64> {
    let rest = data.strip_prefix(EPOCH_PROBE_MAGIC.as_slice())?;
    let bytes: [u8; 8] = rest.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

impl PipelineCache {
    /// The cache a pipeline's descriptor names, when it's this backend's.
    pub(super) fn of(cache: Option<&wgpu::PipelineCache>) -> Option<&PipelineCache> {
        cache.and_then(|cache| cache.as_custom::<PipelineCache>())
    }

    /// Weak reference to the underlying `MTLBinaryArchive` for `XrSpecializer`.
    pub(super) fn archive_weak(&self) -> Option<Weak<ArchiveInner>> {
        self.inner.as_ref().map(Arc::downgrade)
    }

    fn from_parts(
        archive: Option<Obj<dyn MTLBinaryArchive>>,
        backing: ArchiveBacking,
        key: [u8; 32],
        registry_id: u64,
    ) -> Self {
        let added_count = Arc::new(AtomicU64::new(0));
        let inner = archive.map(|archive| {
            register_epoch(registry_id, Arc::clone(&added_count));
            Arc::new(ArchiveInner {
                archive,
                archive_lock: Mutex::new(()),
                added_count,
            })
        });
        Self {
            inner,
            backing,
            key,
            registry_id: if registry_id != 0 { registry_id } else { 0 },
            probe_epoch: None,
            #[cfg(test)]
            misses: AtomicU64::new(0),
        }
    }

    /// The cache, and whether `desc.data` was given and couldn't be used (`fallback: false` makes
    /// that a validation error, as wgpu does; the cache then starts empty either way).
    pub(super) fn new(device: &ProtocolObject<dyn MTLDevice>, desc: &wgpu::PipelineCacheDescriptor<'_>) -> (Self, bool) {
        if let Some(cache_id) = desc.data.and_then(parse_epoch_probe) {
            return (
                Self {
                    inner: None,
                    backing: ArchiveBacking::Memory,
                    key: [0u8; 32],
                    registry_id: 0,
                    probe_epoch: lookup_epoch_counter(cache_id),
                    #[cfg(test)]
                    misses: AtomicU64::new(0),
                },
                false,
            );
        }

        let key = key(device);
        if !super::device::supports_binary_archive(device) {
            return (Self::from_parts(None, ArchiveBacking::Memory, key, 0), desc.data.is_some());
        }

        if let Some(spec) = desc.data.and_then(parse_direct_file_spec) {
            return match spec {
                DirectFileSpec::Empty { cache_id } => {
                    let archive = device
                        .newBinaryArchiveWithDescriptor_error(&MTLBinaryArchiveDescriptor::new())
                        .ok();
                    (Self::from_parts(archive, ArchiveBacking::Memory, key, cache_id), false)
                }
                DirectFileSpec::Path { cache_id, expected_key, path } => {
                    if *expected_key == key
                        && let Some(archive) = load_from_path(device, path)
                    {
                        return (
                            Self::from_parts(
                                Some(archive),
                                ArchiveBacking::Persistent(path.to_path_buf()),
                                key,
                                cache_id,
                            ),
                            false,
                        );
                    }
                    let archive = device
                        .newBinaryArchiveWithDescriptor_error(&MTLBinaryArchiveDescriptor::new())
                        .ok();
                    (Self::from_parts(archive, ArchiveBacking::Memory, key, cache_id), true)
                }
            };
        }

        let archive_bytes = desc
            .data
            .and_then(|data| data.strip_prefix(MAGIC.as_slice())?.strip_prefix(key.as_slice()));
        if let Some((archive, file)) = archive_bytes.and_then(|bytes| load_temp(device, bytes)) {
            return (Self::from_parts(Some(archive), ArchiveBacking::Temp(file), key, 0), false);
        }
        let archive = device
            .newBinaryArchiveWithDescriptor_error(&MTLBinaryArchiveDescriptor::new())
            .ok();
        (Self::from_parts(archive, ArchiveBacking::Memory, key, 0), desc.data.is_some())
    }

    /// Makes a pipeline through the archive: `archives` points the pipeline's descriptor at it,
    /// `make` makes the pipeline with Metal's options, and `add` puts its GPU code in the archive.
    /// A miss compiles as without a cache, on the calling thread, then adds what Metal compiled.
    pub(super) fn make<T>(
        &self,
        archives: impl FnOnce(&NSArray<ProtocolObject<dyn MTLBinaryArchive>>),
        add: impl FnOnce(&ProtocolObject<dyn MTLBinaryArchive>) -> bool,
        make: impl Fn(MTLPipelineOption) -> Result<T, Retained<NSError>>,
    ) -> Result<T, Retained<NSError>> {
        let Some(inner) = &self.inner else {
            return make(MTLPipelineOption::empty());
        };
        let (made, missed) = inner.make(archives, add, make)?;
        #[cfg(test)]
        if missed {
            self.misses.fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(not(test))]
        let _ = missed;
        Ok(made)
    }
}

impl PipelineCacheInterface for PipelineCache {
    fn get_data(&self) -> Option<Vec<u8>> {
        if let Some(counter) = &self.probe_epoch {
            return Some(counter.load(Ordering::Acquire).to_le_bytes().to_vec());
        }
        let inner = self.inner.as_ref()?;
        if inner.added_count.load(Ordering::Acquire) == 0
            && let Some(backing_path) = self.backing.path()
        {
            let guard = inner.archive_lock.lock();
            if inner.added_count.load(Ordering::Acquire) == 0 {
                drop(guard);
                if let Some(bytes) = read_prefixed(backing_path, &self.key) {
                    return Some(bytes);
                }
            }
        }
        let path = temp();
        let serialized = objc2::rc::autoreleasepool(|_| -> Option<()> {
            let u = url(&path)?;
            let _archive_guard = inner.archive_lock.lock();
            inner.archive.serializeToURL_error(&u).ok()?;
            Some(())
        });
        if serialized.is_none() {
            std::fs::remove_file(&path).ok();
            return None;
        }
        let built = read_prefixed(&path, &self.key);
        std::fs::remove_file(&path).ok();
        built
    }
}

impl Drop for PipelineCache {
    fn drop(&mut self) {
        if self.registry_id != 0 {
            unregister_epoch(self.registry_id);
        }
        if let ArchiveBacking::Temp(file) = &self.backing {
            std::fs::remove_file(file).ok();
        }
    }
}