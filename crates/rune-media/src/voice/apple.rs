//! Apple macOS and iOS duplex voice backend built on AudioToolbox's
//! `kAudioUnitSubType_VoiceProcessingIO` (`vpio`) audio unit.
//!
//! Real-time render and input callbacks touch only lock-free [`StreamRings`]
//! atomics and a pre-allocated input scratch buffer: zero heap allocations, zero mutex locks, and
//! every `extern "C"` boundary is guarded by `catch_unwind`.

#![allow(unsafe_code)]

mod unit;

#[cfg(target_os = "ios")]
use super::ios::IosSession;
#[cfg(target_os = "macos")]
use super::macos::MacDeviceListeners;
use super::ring::StreamRings;
use super::worker::{DeviceFactory, Signal, VoiceDevice};
use super::{ValidatedSpec, VoiceError};
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::NSString;
use std::sync::Arc;

use unit::AppleVoiceUnit;
#[cfg(all(test, target_os = "macos"))]
pub(super) use unit::has_voice_processing_component;

/// This platform provides a native `VoiceProcessingIO` backend.
pub(super) const IS_SUPPORTED: bool = true;

/// Refuses to open in a bundled `.app` missing `NSMicrophoneUsageDescription`, preventing macOS
/// and iOS TCC from terminating the process on first `start()`. Unbundled CLI/test binaries return
/// `Ok(())` because the OS attributes them to the launching terminal.
pub(super) fn preflight() -> Result<(), VoiceError> {
    autoreleasepool(|_| {
        let Some(bundle_cls) = AnyClass::get(c"NSBundle") else {
            return Ok(());
        };
        // SAFETY: `NSBundle` class and instance selectors match Foundation's Objective-C ABI.
        unsafe {
            let bundle: Option<Retained<AnyObject>> = msg_send![bundle_cls, mainBundle];
            let Some(bundle) = bundle else {
                return Ok(());
            };
            let path: Option<Retained<NSString>> = msg_send![&*bundle, bundlePath];
            if !path.is_some_and(|p| p.to_string().ends_with(".app")) {
                return Ok(());
            }
            let key = NSString::from_str("NSMicrophoneUsageDescription");
            let value: Option<Retained<AnyObject>> =
                msg_send![&*bundle, objectForInfoDictionaryKey: &*key];
            match value {
                Some(_) => Ok(()),
                None => Err(VoiceError::PermissionDenied(
                    "the app's Info.plist has no NSMicrophoneUsageDescription, so the system won't allow microphone access".to_owned(),
                )),
            }
        }
    })
}

struct AppleVoiceDevice {
    spec: ValidatedSpec,
    rings: Arc<StreamRings>,
    signal: Signal,
    unit: Option<AppleVoiceUnit>,
    #[cfg(target_os = "macos")]
    listeners: Option<MacDeviceListeners>,
    #[cfg(target_os = "ios")]
    session: Option<IosSession>,
}

impl VoiceDevice for AppleVoiceDevice {
    fn start(&mut self) -> Result<(), String> {
        if self.unit.is_some() {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if self.listeners.is_none() {
            self.listeners = Some(MacDeviceListeners::register(&self.signal));
        }
        #[cfg(target_os = "ios")]
        {
            let session = self
                .session
                .get_or_insert_with(|| IosSession::new(&self.signal));
            session.activate(self.spec.sample_rate)?;
        }
        match AppleVoiceUnit::open(&self.spec, Arc::clone(&self.rings)) {
            Ok(unit) => {
                self.unit = Some(unit);
                Ok(())
            }
            Err(err) => {
                #[cfg(target_os = "ios")]
                if let Some(session) = &self.session {
                    session.deactivate();
                }
                Err(err)
            }
        }
    }

    fn stop(&mut self) {
        self.unit = None;
        #[cfg(target_os = "ios")]
        if let Some(session) = &self.session {
            session.deactivate();
        }
    }

    fn rebuild(&mut self) -> Result<(), String> {
        self.unit = None;
        #[cfg(target_os = "ios")]
        {
            let session = self
                .session
                .get_or_insert_with(|| IosSession::new(&self.signal));
            session.activate(self.spec.sample_rate)?;
        }
        let unit = AppleVoiceUnit::open(&self.spec, Arc::clone(&self.rings))?;
        self.unit = Some(unit);
        Ok(())
    }

    fn set_muted(&mut self, muted: bool) {
        if let Some(unit) = &self.unit {
            unit.apply_muted(muted);
        }
    }

    fn set_echo_cancellation(&mut self, enabled: bool) {
        if let Some(unit) = &self.unit {
            unit.apply_echo_cancellation(enabled);
        }
    }

    fn dispose(&mut self) {
        self.unit = None;
        #[cfg(target_os = "macos")]
        {
            self.listeners = None;
        }
        #[cfg(target_os = "ios")]
        {
            if let Some(session) = self.session.take() {
                session.deactivate();
                drop(session);
            }
        }
    }
}

impl Drop for AppleVoiceDevice {
    fn drop(&mut self) {
        self.dispose();
    }
}

pub(super) fn device_factory() -> DeviceFactory {
    Box::new(|spec, rings, signal| {
        Box::new(AppleVoiceDevice {
            spec,
            rings,
            signal,
            unit: None,
            #[cfg(target_os = "macos")]
            listeners: None,
            #[cfg(target_os = "ios")]
            session: None,
        })
    })
}
