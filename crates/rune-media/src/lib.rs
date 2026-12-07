//! Media playback, zero-copy native video surfaces and audio recording for Rune. Apps normally
//! reach these types through `rune`, which re-exports them.

pub mod audio;
mod lock;
pub mod native_surface;
pub mod recorder;
pub mod video;
pub mod voice;
#[cfg(all(test, not(target_os = "windows")))]
#[path = "video/windows/state.rs"]
#[allow(dead_code)]
mod windows_state;

pub use audio::AudioBackend;
pub use audio::AudioClip;
pub use audio::AudioClipError;
pub use audio::AudioClipPlayer;
pub use audio::AudioEvent;
pub use audio::AudioInputCallback;
pub use audio::AudioInputConfig;
pub use audio::AudioInputDevice;
pub use audio::AudioInputError;
pub use audio::AudioInputFeeder;
pub use audio::AudioInputState;
pub use audio::AudioInputStream;
pub use audio::AudioLoopBounds;
pub use audio::AudioOutput;
pub use audio::AudioOutputError;
pub use audio::AudioOutputSpec;
pub use audio::AudioOutputState;
pub use audio::AudioPosition;
pub use audio::AudioPushError;
pub use audio::AudioRenderCallback;
pub use audio::AudioRenderInfo;
pub use audio::AudioTrim;
pub use audio::SampleFormat;
pub use audio::list_audio_input_devices;
pub use native_surface::NativeSurface;
pub use native_surface::SurfaceFit;
pub use native_surface::SurfacePlace;
pub use recorder::FakeMicrophone;
pub use recorder::Level;
pub use recorder::MicPermission;
pub use recorder::RecordFormat;
pub use recorder::Recorder;
pub use recorder::RecorderState;
pub use recorder::Recording;
pub use video::ByteStream;
pub use video::MediaInfo;
pub use video::MediaRequest;
pub use video::MediaSource;
pub use video::MediaStream;
pub use video::Player;
pub use video::PlayerState;
pub use video::Thumbnail;
pub use video::ThumbnailPrecision;
pub use video::ThumbnailRequest;
pub use video::Thumbnails;
pub use video::Video;
pub use video::probe_media;
pub use voice::FakeVoice;
pub use voice::Voice;
pub use voice::VoiceError;
pub use voice::VoiceEvent;
pub use voice::VoiceMic;
pub use voice::VoicePushError;
pub use voice::VoiceSpeaker;
pub use voice::VoiceSpec;
pub use voice::VoiceState;
