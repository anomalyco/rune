//! Fallback backend for targets without a native text-to-speech implementation.

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::machine::{SpeechBackend, SpeechSink};
use crate::model::{SpeechError, SpeechOptions, SpeechVoice, UtteranceId};

pub(crate) struct UnsupportedBackend;

impl UnsupportedBackend {
    pub(crate) fn new(_sink: SpeechSink) -> Arc<dyn SpeechBackend> {
        Arc::new(Self)
    }
}

impl SpeechBackend for UnsupportedBackend {
    fn is_available(&self) -> bool {
        false
    }

    fn voices(&self) -> Arc<[SpeechVoice]> {
        Arc::from([])
    }

    fn refresh_voices(&self) {}

    fn speak_utterance(
        &self,
        _id: UtteranceId,
        _text: &str,
        _options: &SpeechOptions,
    ) -> Result<(), SpeechError> {
        Err(SpeechError::Unsupported)
    }

    fn pause(&self) -> Result<(), SpeechError> {
        Err(SpeechError::Unsupported)
    }

    fn resume(&self) -> Result<(), SpeechError> {
        Err(SpeechError::Unsupported)
    }

    fn stop(&self) {}
}