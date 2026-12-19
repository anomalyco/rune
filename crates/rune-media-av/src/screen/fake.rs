//! Thread-local [`FakeScreenCapture`] test double for deterministic headless testing of screen
//! capture permission, enumeration, thumbnails, picker modes, and synthetic frame delivery.

#![forbid(unsafe_code)]

use super::{
    CaptureState, MAX_THUMBNAIL_SIDE, MediaPermission, ScreenCaptureConfig, ScreenCaptureError,
    ScreenListOptions, ScreenPickerKind, ScreenSourceInfo, ScreenTarget, clean_string,
    fit_thumbnail_size, normalize_sources,
};
use crate::lock::lock;
use crate::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface};
use rune_core::HashMap;
use rune_image::Pixels;
use std::cell::RefCell;
use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};

const INITIAL_FRAME_DIM: u32 = 4;

struct FakeActiveSession {
    id: u64,
    source_id: Option<String>,
    surface: NativeSurface,
    state: Arc<CaptureState>,
}

struct FakeScreenCaptureState {
    permission: MediaPermission,
    answer: MediaPermission,
    picker_kind: ScreenPickerKind,
    sources: Vec<ScreenSourceInfo>,
    thumbnails: HashMap<String, Pixels>,
    system_picker_choice: Option<String>,
    cancel_system_picker: bool,
    emit_initial_frame: bool,
    next_session_id: u64,
    frame_seq: u64,
    active: Vec<FakeActiveSession>,
    started: Vec<(ScreenTarget, ScreenCaptureConfig)>,
}

impl Default for FakeScreenCaptureState {
    fn default() -> Self {
        Self {
            permission: MediaPermission::Granted,
            answer: MediaPermission::Granted,
            picker_kind: ScreenPickerKind::InApp,
            sources: Vec::new(),
            thumbnails: HashMap::default(),
            system_picker_choice: None,
            cancel_system_picker: false,
            emit_initial_frame: true,
            next_session_id: 1,
            frame_seq: 0,
            active: Vec::new(),
            started: Vec::new(),
        }
    }
}

rune_core::tls::thread_local! {
    static INSTALLED_FAKE: RefCell<Option<FakeScreenCapture>> = const { RefCell::new(None) };
}

/// Controllable, thread-local fake screen-capture backend for headless tests.
///
/// While installed via [`install`](Self::install), [`ScreenCapture`](super::ScreenCapture) and
/// [`ScreenSource`](super::ScreenSource) read from this instance instead of calling host capture
/// APIs. Clones share the same state, and dropping the returned [`FakeScreenCaptureGuard`]
/// restores the previous override on the current thread (including during panic unwinding).
#[derive(Clone, Default)]
pub struct FakeScreenCapture {
    state: Arc<Mutex<FakeScreenCaptureState>>,
}

impl fmt::Debug for FakeScreenCapture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let g = lock(&self.state);
        f.debug_struct("FakeScreenCapture")
            .field("permission", &g.permission)
            .field("answer", &g.answer)
            .field("picker_kind", &g.picker_kind)
            .field("sources", &g.sources)
            .field("active_count", &g.active.len())
            .finish()
    }
}

impl FakeScreenCapture {
    /// Creates a fake backend with [`MediaPermission::Granted`], [`ScreenPickerKind::InApp`],
    /// and no sources.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the initial permission state (builder style; default [`MediaPermission::Granted`]).
    #[must_use]
    pub fn permission(self, permission: MediaPermission) -> Self {
        self.set_permission(permission);
        self
    }

    /// Sets the outcome when resolving [`MediaPermission::Undetermined`] (builder style; default
    /// [`MediaPermission::Granted`]).
    #[must_use]
    pub fn answers(self, answer: MediaPermission) -> Self {
        self.set_answer(answer);
        self
    }

    /// Sets the picker model returned by [`ScreenCapture::picker_kind`](super::ScreenCapture::picker_kind)
    /// (builder style; default [`ScreenPickerKind::InApp`]).
    #[must_use]
    pub fn picker_kind(self, kind: ScreenPickerKind) -> Self {
        self.set_picker_kind(kind);
        self
    }

    /// Adds a shareable source (builder style).
    #[must_use]
    pub fn source(self, source: ScreenSourceInfo) -> Self {
        self.add_source(source);
        self
    }

    /// Replaces all shareable sources (builder style).
    #[must_use]
    pub fn sources(self, sources: impl IntoIterator<Item = ScreenSourceInfo>) -> Self {
        self.set_sources(sources);
        self
    }

    /// Registers a thumbnail for `source_id` (builder style). Scaled down to fit
    /// `max_size.min(4096)` when queried via [`ScreenSource::thumbnail`](super::ScreenSource::thumbnail).
    #[must_use]
    pub fn thumbnail(self, source_id: impl Into<String>, pixels: Pixels) -> Self {
        self.set_thumbnail(source_id, pixels);
        self
    }

    /// Sets the synthetic source ID attributed to [`ScreenTarget::SystemPicker`] captures
    /// (builder style).
    #[must_use]
    pub fn system_picker_choice(self, source_id: impl Into<String>) -> Self {
        let cleaned = clean_string(&source_id.into());
        lock(&self.state).system_picker_choice = (!cleaned.is_empty()).then_some(cleaned);
        self
    }

    /// Configures whether [`ScreenTarget::SystemPicker`] fails with
    /// [`ScreenCaptureError::Cancelled`] (builder style; default `false`).
    #[must_use]
    pub fn cancel_system_picker(self, cancel: bool) -> Self {
        lock(&self.state).cancel_system_picker = cancel;
        self
    }

    /// Controls whether [`ScreenCapture::start`](super::ScreenCapture::start) pushes an initial
    /// synthetic 4x4 BGRA frame onto the capture's [`NativeSurface`] (builder style; default
    /// `true`).
    #[must_use]
    pub fn emit_initial_frame(self, emit: bool) -> Self {
        lock(&self.state).emit_initial_frame = emit;
        self
    }

    /// Updates the current permission state across all clones.
    pub fn set_permission(&self, permission: MediaPermission) {
        lock(&self.state).permission = permission;
    }

    /// Updates the answer used when resolving [`MediaPermission::Undetermined`].
    pub fn set_answer(&self, answer: MediaPermission) {
        lock(&self.state).answer = answer;
    }

    /// Updates the reported [`ScreenPickerKind`].
    pub fn set_picker_kind(&self, kind: ScreenPickerKind) {
        lock(&self.state).picker_kind = kind;
    }

    /// Adds or replaces a shareable source by ID.
    pub fn add_source(&self, source: ScreenSourceInfo) {
        let cleaned_id = clean_string(&source.id);
        let mut g = lock(&self.state);
        let mut list = std::mem::take(&mut g.sources);
        if !cleaned_id.is_empty() {
            list.retain(|existing| existing.id != cleaned_id);
        }
        list.push(source);
        g.sources = normalize_sources(list, None);
    }

    /// Removes the source with matching `id`. Returns `true` if one was removed.
    pub fn remove_source(&self, id: &str) -> bool {
        let target = clean_string(id);
        let mut g = lock(&self.state);
        let before = g.sources.len();
        g.sources.retain(|src| src.id != target);
        g.thumbnails.remove(&target);
        g.sources.len() != before
    }

    /// Replaces all shareable sources.
    pub fn set_sources(&self, sources: impl IntoIterator<Item = ScreenSourceInfo>) {
        let normalized = normalize_sources(sources.into_iter().collect(), None);
        lock(&self.state).sources = normalized;
    }

    /// Registers or replaces the thumbnail returned for `source_id`. Scaled down to fit
    /// `max_size.min(4096)` when queried via [`ScreenSource::thumbnail`](super::ScreenSource::thumbnail).
    pub fn set_thumbnail(&self, source_id: impl Into<String>, pixels: Pixels) {
        let key = clean_string(&source_id.into());
        if !key.is_empty() {
            lock(&self.state).thumbnails.insert(key, pixels);
        }
    }

    /// Pushes a deterministic moving BGRA test frame of `width x height` to every active session.
    /// Returns the number of sessions that received the frame.
    pub fn push_test_frame(&self, width: u32, height: u32) -> Result<usize, String> {
        let (targets, seq) = {
            let mut g = lock(&self.state);
            g.frame_seq = g.frame_seq.wrapping_add(1);
            let seq = g.frame_seq;
            let targets: Vec<NativeSurface> = g.active.iter().map(|s| s.surface.clone()).collect();
            (targets, seq)
        };
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "frame dimensions overflowed".to_owned())?;
        let bgra = make_pattern_bgra(len, seq);
        for surface in &targets {
            surface.push_bytes(
                ByteFrame {
                    width,
                    height,
                    format: Format::Bgra,
                    color: ColorInfo::default(),
                    planes: [bgra.clone(), Vec::new()],
                },
                seq,
            )?;
        }
        Ok(targets.len())
    }

    /// Pushes caller-supplied packed BGRA8 pixels (`width * height * 4` bytes) to every active
    /// session. Returns the number of sessions that received the frame.
    pub fn push_bgra_frame(&self, width: u32, height: u32, bgra: &[u8]) -> Result<usize, String> {
        let (targets, seq) = {
            let mut g = lock(&self.state);
            g.frame_seq = g.frame_seq.wrapping_add(1);
            let seq = g.frame_seq;
            let targets: Vec<NativeSurface> = g.active.iter().map(|s| s.surface.clone()).collect();
            (targets, seq)
        };
        for surface in &targets {
            surface.push_bytes(
                ByteFrame {
                    width,
                    height,
                    format: Format::Bgra,
                    color: ColorInfo::default(),
                    planes: [bgra.to_vec(), Vec::new()],
                },
                seq,
            )?;
        }
        Ok(targets.len())
    }

    /// Pushes packed BGRA8 pixels only to active sessions targeting `source_id`.
    pub fn push_bgra_frame_for(
        &self,
        source_id: &str,
        width: u32,
        height: u32,
        bgra: &[u8],
    ) -> Result<usize, String> {
        let cleaned = clean_string(source_id);
        let (targets, seq) = {
            let mut g = lock(&self.state);
            g.frame_seq = g.frame_seq.wrapping_add(1);
            let seq = g.frame_seq;
            let targets: Vec<NativeSurface> = g
                .active
                .iter()
                .filter(|s| s.source_id.as_deref() == Some(cleaned.as_str()))
                .map(|s| s.surface.clone())
                .collect();
            (targets, seq)
        };
        for surface in &targets {
            surface.push_bytes(
                ByteFrame {
                    width,
                    height,
                    format: Format::Bgra,
                    color: ColorInfo::default(),
                    planes: [bgra.to_vec(), Vec::new()],
                },
                seq,
            )?;
        }
        Ok(targets.len())
    }

    /// Simulates an OS-initiated termination with `error` on all currently active fake sessions.
    pub fn fail_active(&self, error: ScreenCaptureError) -> usize {
        let states: Vec<Arc<CaptureState>> = {
            let mut g = lock(&self.state);
            g.active.drain(..).map(|s| s.state).collect()
        };
        let count = states.len();
        for state in states {
            state.fail(error.clone());
        }
        count
    }

    /// Number of currently active capture sessions started against this fake.
    pub fn active_count(&self) -> usize {
        lock(&self.state).active.len()
    }

    /// Snapshot of every `(target, config)` passed to a successful
    /// [`ScreenCapture::start`](super::ScreenCapture::start) call on this fake.
    pub fn started_configs(&self) -> Vec<(ScreenTarget, ScreenCaptureConfig)> {
        lock(&self.state).started.clone()
    }

    /// Installs this fake on the current thread and returns a [`FakeScreenCaptureGuard`] that
    /// restores the previous override on drop.
    pub fn install(&self) -> FakeScreenCaptureGuard {
        let next = self.clone();
        let previous = INSTALLED_FAKE
            .try_with(|cell| cell.borrow_mut().replace(next))
            .ok()
            .flatten();
        FakeScreenCaptureGuard {
            previous,
            _not_send: PhantomData,
        }
    }

    /// Clears any [`FakeScreenCapture`] installed on the current thread.
    pub fn uninstall() {
        INSTALLED_FAKE
            .try_with(|cell| cell.borrow_mut().take())
            .ok();
    }
}

/// Scoped RAII guard returned by [`FakeScreenCapture::install`].
///
/// Restores whichever [`FakeScreenCapture`] was previously installed on the current thread (or
/// none) when dropped, including on early return or panic unwinding.
#[must_use = "dropping FakeScreenCaptureGuard immediately restores the previous thread-local fake screen capture"]
pub struct FakeScreenCaptureGuard {
    previous: Option<FakeScreenCapture>,
    _not_send: PhantomData<*const ()>,
}

impl fmt::Debug for FakeScreenCaptureGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeScreenCaptureGuard")
            .field("has_previous", &self.previous.is_some())
            .finish()
    }
}

impl Drop for FakeScreenCaptureGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        INSTALLED_FAKE
            .try_with(|cell| std::mem::replace(&mut *cell.borrow_mut(), previous))
            .ok();
    }
}

pub(super) struct FakeSessionHandle {
    state: Arc<Mutex<FakeScreenCaptureState>>,
    session_id: u64,
}

impl Drop for FakeSessionHandle {
    fn drop(&mut self) {
        let mut g = lock(&self.state);
        g.active.retain(|s| s.id != self.session_id);
    }
}

fn make_pattern_bgra(len: usize, seq: u64) -> Vec<u8> {
    let shift = (seq & 0xff) as u8;
    let mut out = vec![0u8; len];
    for (idx, px) in out.chunks_exact_mut(4).enumerate() {
        let v = (idx as u8).wrapping_add(shift);
        px[0] = v;
        px[1] = v.wrapping_mul(3);
        px[2] = v.wrapping_add(64);
        px[3] = 255;
    }
    out
}

fn installed() -> Option<FakeScreenCapture> {
    INSTALLED_FAKE
        .try_with(|cell| cell.borrow().clone())
        .ok()
        .flatten()
}

pub(super) fn installed_picker_kind() -> Option<ScreenPickerKind> {
    installed().map(|fake| lock(&fake.state).picker_kind)
}

pub(super) fn installed_permission() -> Option<MediaPermission> {
    installed().map(|fake| lock(&fake.state).permission)
}

pub(super) fn request_installed_permission() -> Option<MediaPermission> {
    installed().map(|fake| {
        let mut g = lock(&fake.state);
        if g.permission == MediaPermission::Undetermined {
            g.permission = g.answer;
        }
        g.permission
    })
}

pub(super) fn installed_sources(options: &ScreenListOptions) -> Option<Vec<ScreenSourceInfo>> {
    installed().map(|fake| {
        let g = lock(&fake.state);
        if g.picker_kind == ScreenPickerKind::SystemOwned {
            return Vec::new();
        }
        normalize_sources(g.sources.clone(), Some(options))
    })
}

fn fit_fake_thumbnail(pixels: Pixels, max_size: u32) -> Option<Pixels> {
    let cap = max_size.min(MAX_THUMBNAIL_SIDE);
    if cap == 0 {
        return None;
    }
    let (w, h) = pixels.size();
    if w == 0 || h == 0 {
        return None;
    }
    if w <= cap && h <= cap {
        return Some(pixels);
    }
    pixels.with_rgba(|sw, sh, src| {
        let expected = (sw as usize).checked_mul(sh as usize)?.checked_mul(4)?;
        if sw == 0 || sh == 0 || src.len() < expected {
            return None;
        }
        let [tw, th] = fit_thumbnail_size(sw, sh, cap);
        let out_len = (tw as usize).checked_mul(th as usize)?.checked_mul(4)?;
        let mut out = Vec::with_capacity(out_len);
        let sw_usize = sw as usize;
        let sw_u64 = u64::from(sw);
        let sh_u64 = u64::from(sh);
        let tw_u64 = u64::from(tw);
        let th_u64 = u64::from(th);
        for y in 0..th {
            let sy = ((u64::from(y) * sh_u64) / th_u64) as usize;
            let row = sy * sw_usize;
            for x in 0..tw {
                let sx = ((u64::from(x) * sw_u64) / tw_u64) as usize;
                let off = (row + sx) * 4;
                out.extend_from_slice(&src[off..off + 4]);
            }
        }
        Some(Pixels::from_rgba(tw, th, out))
    })?
}

pub(super) fn installed_thumbnail(source_id: &str, max_size: u32) -> Option<Option<Pixels>> {
    installed().map(|fake| {
        let pixels = lock(&fake.state).thumbnails.get(source_id).cloned()?;
        fit_fake_thumbnail(pixels, max_size)
    })
}

pub(super) fn start_installed(
    target: &ScreenTarget,
    config: &ScreenCaptureConfig,
    surface: &NativeSurface,
    capture_state: Arc<CaptureState>,
) -> Option<Result<FakeSessionHandle, ScreenCaptureError>> {
    let fake = installed()?;
    let result = {
        let mut g = lock(&fake.state);
        if matches!(target, ScreenTarget::SystemPicker)
            && g.picker_kind == ScreenPickerKind::SystemOwned
            && g.permission == MediaPermission::Undetermined
        {
            g.permission = g.answer;
        }
        match g.permission {
            MediaPermission::Granted => {}
            MediaPermission::Denied | MediaPermission::Restricted => {
                return Some(Err(ScreenCaptureError::PermissionDenied(
                    "screen recording permission is denied".into(),
                )));
            }
            MediaPermission::Undetermined => {
                return Some(Err(ScreenCaptureError::PermissionDenied(
                    "screen recording permission has not been granted".into(),
                )));
            }
        }

        let resolved_source = match target {
            ScreenTarget::Source(id) => {
                if !g.sources.iter().any(|src| src.id == *id) {
                    return Some(Err(ScreenCaptureError::SourceNotFound(format!(
                        "screen source '{id}' was not found"
                    ))));
                }
                Some(id.clone())
            }
            ScreenTarget::SystemPicker => {
                if g.cancel_system_picker {
                    return Some(Err(ScreenCaptureError::Cancelled(
                        "screen picker was cancelled".into(),
                    )));
                }
                g.system_picker_choice.clone()
            }
        };

        let session_id = g.next_session_id;
        g.next_session_id = g.next_session_id.wrapping_add(1);
        g.active.push(FakeActiveSession {
            id: session_id,
            source_id: resolved_source,
            surface: surface.clone(),
            state: capture_state,
        });
        g.started.push((target.clone(), config.clone()));
        let emit_seq = if g.emit_initial_frame {
            g.frame_seq = g.frame_seq.wrapping_add(1);
            Some(g.frame_seq)
        } else {
            None
        };
        (session_id, emit_seq)
    };

    let (session_id, emit_seq) = result;
    if let Some(seq) = emit_seq {
        let len = (INITIAL_FRAME_DIM * INITIAL_FRAME_DIM * 4) as usize;
        surface
            .push_bytes(
                ByteFrame {
                    width: INITIAL_FRAME_DIM,
                    height: INITIAL_FRAME_DIM,
                    format: Format::Bgra,
                    color: ColorInfo::default(),
                    planes: [make_pattern_bgra(len, seq), Vec::new()],
                },
                seq,
            )
            .ok();
    }

    Some(Ok(FakeSessionHandle {
        state: fake.state,
        session_id,
    }))
}
