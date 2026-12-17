//! Media playback, zero-copy native video surfaces and audio recording for Rune. Apps normally
//! reach these types through `rune`, which re-exports them.

pub mod audio;
pub mod clock;
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video",
    test
))]
mod dxbc_archive;
#[cfg(test)]
mod dxbc_archive_tests;
pub mod frame;
pub mod grade;
pub mod native_surface;
pub(crate) use native_surface::lock;
pub mod recorder;
pub mod remote;
pub mod thumbnail;
pub mod video;
pub mod voice;
#[cfg(feature = "wgsl-compiler")]
mod wgsl_bridge;

#[inline]
pub(crate) fn register_wgsl_compiler() {
    #[cfg(feature = "wgsl-compiler")]
    wgsl_bridge::install();
}
#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(crate) mod win_com;
#[cfg(all(test, not(all(target_os = "windows", feature = "windows-media"))))]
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
pub use audio::AudioMixerOutput;
pub use audio::AudioOutput;
pub use audio::AudioOutputError;
pub use audio::AudioOutputSpec;
pub use audio::AudioOutputState;
pub use audio::AudioPosition;
pub use audio::AudioPushError;
pub use audio::AudioRenderCallback;
pub use audio::AudioRenderInfo;
pub use audio::AudioTrim;
pub use audio::BeatMarker;
pub use audio::CallbackPcmSource;
pub use audio::MixerConfig;
pub use audio::MixerError;
pub use audio::MixerEvent;
pub use audio::MixerEventKind;
pub use audio::MultiTrackMixer;
pub use audio::OutputLimiter;
pub use audio::PcmWindowSource;
pub use audio::PcmWindowStreamer;
pub use audio::SampleFormat;
pub use audio::ScrubError;
pub use audio::ShuttleConfig;
pub use audio::ShuttleEffect;
pub use audio::ShuttleEffects;
pub use audio::ShuttleEvent;
pub use audio::ShuttleRate;
pub use audio::ShuttleState;
pub use audio::ShuttleTransport;
pub use audio::SoloMode;
pub use audio::StreamingPcmRing;
pub use audio::TrackConfig;
pub use audio::TrackHandle;
pub use audio::TrackId;
pub use audio::TrackRole;
pub use audio::WaveformBin;
pub use audio::WaveformBuilder;
pub use audio::WaveformConfig;
pub use audio::WaveformError;
pub use audio::WaveformJob;
pub use audio::WaveformLevel;
pub use audio::WaveformMipmap;
pub use audio::WaveformProgress;
pub use audio::WaveformState;
pub use audio::WindowStreamConfig;
pub use audio::list_audio_input_devices;
pub use audio::step_shuttle;
pub use clock::BarrierFailure;
pub use clock::BarrierStatus;
pub use clock::ClockError;
pub use clock::ClockMode;
pub use clock::FrameBarrier;
pub use clock::FrameClock;
pub use clock::FrameIndex;
pub use clock::FrameRate;
pub use clock::RationalTime;
pub use clock::ReadinessKind;
pub use clock::ReadinessToken;
pub use clock::RealtimeStep;
pub use clock::SeekReceipt;
pub use clock::TokenResolution;
pub use frame::AcquireOutcome;
pub use frame::BackpressureReason;
pub use frame::CacheStats;
pub use frame::CancelToken;
pub use frame::CompleteOutcome;
pub use frame::CropRect;
pub use frame::DecodePriority;
pub use frame::DecodeTicket;
pub use frame::DisplayGeometry;
pub use frame::Flip;
pub use frame::FrameBudget;
pub use frame::FrameError;
pub use frame::FrameKey;
pub use frame::FrameMemory;
pub use frame::FrameRequest;
pub use frame::FrameRingCache;
pub use frame::FrameStorageKind;
pub use frame::InsertOutcome;
pub use frame::MAX_FRAME_DIMENSION;
pub use frame::NeighborWindow;
pub use frame::Rotation;
pub use frame::SampleAspect;
pub use frame::ScrubDirection;
pub use frame::TimelineClip;
pub use frame::VideoFrame;
pub use frame::VideoFrameBuilder;
pub use frame::WarmupPlan;
pub use frame::WeakVideoFrame;
pub use grade::{
    AscCdl, BuiltInPass, CustomPass, FilmGrain, GradeChain, GradeConfig, GradeError, GradeInput,
    GradeOutput, GradePassReport, GradeRunner, GradeStage, GradingSpace, Lut3d, LutError,
    LutInterpolation, LutStage, PipelineCacheStats, PipelineKey, PreviewBlur, PrimaryGrade,
    RgbaImageF32, TargetPool, TargetPoolStats, WipeComposite, WipeMode,
};
pub use native_surface::NativeSurface;
pub use native_surface::SurfaceFit;
pub use native_surface::SurfacePlace;
pub use recorder::FakeMicrophone;
pub use recorder::Level;
pub use recorder::MicPermission;
pub use recorder::RecordFormat;
pub use recorder::Recorder;
pub use recorder::RecorderConfig;
pub use recorder::RecorderState;
pub use recorder::Recording;
pub use remote::ByteRange;
pub use remote::ChunkCache;
pub use remote::ChunkCacheConfig;
pub use remote::ChunkCacheStats;
pub use remote::ChunkInsertOutcome;
pub use remote::ContentRange;
pub use remote::DEFAULT_CHUNK_SIZE;
pub use remote::DEFAULT_MAX_CHUNKS;
pub use remote::DEFAULT_MAX_DISK_BYTES;
pub use remote::DEFAULT_MAX_MEMORY_BYTES;
pub use remote::FetchError;
pub use remote::FetchErrorKind;
pub use remote::FetchMethod;
pub use remote::FetchRequest;
pub use remote::FetchResponse;
pub use remote::HttpRangeConfig;
pub use remote::HttpRangeStream;
pub use remote::HttpRangeStreamBuilder;
pub use remote::MAX_CHUNK_SIZE;
pub use remote::MAX_REDIRECTS_CAP;
pub use remote::MIN_CHUNK_SIZE;
pub use remote::PrefetchConfig;
pub use remote::PrefetchPlan;
pub use remote::RangeFetcher;
pub use remote::RangeSpan;
pub use remote::ReconnectDecision;
pub use remote::ReconnectPolicy;
pub use remote::RedirectGuard;
pub use remote::RedirectStep;
pub use remote::RemoteClock;
pub use remote::RemoteError;
pub use remote::ResourceValidators;
pub use remote::SeekCoalescer;
pub use remote::SystemClock;
pub use remote::TransportMachine;
pub use remote::TransportSnapshot;
pub use remote::TransportState;
pub use remote::UrlPolicy;
pub use remote::UrlScheme;
pub use remote::ValidatedUrl;
pub use remote::coalesce_spans;
pub use remote::parse_retry_after_secs;
pub use thumbnail::DEFAULT_FALLBACK_GOP_WINDOW;
pub use thumbnail::DEFAULT_THUMBNAIL_MAX_SIDE;
pub use thumbnail::DecodedThumbnail;
pub use thumbnail::GopBatch;
pub use thumbnail::GopBatchPlan;
pub use thumbnail::GopDecodeRequest;
pub use thumbnail::GopDecoderFactory;
pub use thumbnail::GopDecoderSession;
pub use thumbnail::GopIndex;
pub use thumbnail::GopRange;
pub use thumbnail::KeyframeEntry;
pub use thumbnail::MAX_THUMBNAIL_DIMENSION;
pub use thumbnail::StripBatchStats;
pub use thumbnail::StripCancelToken;
pub use thumbnail::StripSampleCallback;
pub use thumbnail::StripSampleEvent;
pub use thumbnail::StripScopeId;
pub use thumbnail::ThumbnailAssetId;
pub use thumbnail::ThumbnailCacheBudget;
pub use thumbnail::ThumbnailCacheInsert;
pub use thumbnail::ThumbnailCacheKey;
pub use thumbnail::ThumbnailCacheStats;
pub use thumbnail::ThumbnailLayout;
pub use thumbnail::ThumbnailPoolConfig;
pub use thumbnail::ThumbnailPoolStats;
pub use thumbnail::ThumbnailQuality;
pub use thumbnail::ThumbnailSample;
pub use thumbnail::ThumbnailSizeMode;
pub use thumbnail::ThumbnailSizeSpec;
pub use thumbnail::ThumbnailSlotState;
pub use thumbnail::ThumbnailStripCache;
pub use thumbnail::ThumbnailStripError;
pub use thumbnail::ThumbnailStripHandle;
pub use thumbnail::ThumbnailStripPool;
pub use thumbnail::ThumbnailStripRequest;
pub use thumbnail::TimestampTarget;
pub use thumbnail::plan_gop_batches;
pub use thumbnail::resolve_thumbnail_layout;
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
