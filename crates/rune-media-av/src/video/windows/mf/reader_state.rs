//! The source reader's streaming lifecycle, deciding whether a seek repositions in place or
//! rebuilds the reader first.

/// Streaming lifecycle of one `IMFSourceReader` for seek-time reset decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum ReaderState {
    /// Fresh `IMFSourceReader` before any `ReadSample`; seeking repositions in place.
    Fresh,
    /// `ReadSample` has started the decoder MFT's streaming pipeline.
    Streaming { hardware_video: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum ReaderEvent {
    Read,
    HardwareConfirmed,
    Seek { has_video: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum SeekAction {
    /// Call `IMFSourceReader::SetCurrentPosition` on the current reader.
    InPlace,
    /// Release and recreate `IMFSourceReader` on the same `IMFMediaSource` before seeking so
    /// `msmpeg2vdec.dll`'s `ThreadedDecode` worker never races flush/drain in
    /// `CMFSampleList::WaitForMoreData`.
    RebuildThenSeek,
}

pub(in super::super) fn step_reader(state: &mut ReaderState, event: ReaderEvent) -> Option<SeekAction> {
    match (*state, event) {
        (ReaderState::Fresh, ReaderEvent::Read) => {
            *state = ReaderState::Streaming { hardware_video: false };
            None
        }
        (ReaderState::Streaming { .. }, ReaderEvent::Read) => None,
        (ReaderState::Fresh | ReaderState::Streaming { .. }, ReaderEvent::HardwareConfirmed) => {
            *state = ReaderState::Streaming { hardware_video: true };
            None
        }
        (ReaderState::Fresh, ReaderEvent::Seek { .. })
        | (ReaderState::Streaming { hardware_video: true }, ReaderEvent::Seek { .. })
        | (ReaderState::Streaming { hardware_video: false }, ReaderEvent::Seek { has_video: false }) => Some(SeekAction::InPlace),
        (ReaderState::Streaming { hardware_video: false }, ReaderEvent::Seek { has_video: true }) => {
            *state = ReaderState::Fresh;
            Some(SeekAction::RebuildThenSeek)
        }
    }
}
