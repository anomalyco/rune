package dev.rune

import android.content.Context
import android.graphics.ImageFormat
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTimestamp
import android.media.AudioTrack
import android.media.Image
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaDataSource
import android.media.MediaExtractor
import android.media.MediaFormat
import android.media.PlaybackParams
import android.net.Uri
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.view.Surface
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.nio.ByteOrder
import java.util.Locale
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * Android hardware-accelerated video and audio player built on [MediaExtractor], [MediaCodec],
 * [ImageReader] (`YUV_420_888`), and [AudioTrack] (API 26+, AndroidX-free).
 *
 * Enforces strict frame-dimension and buffer bounds before configuring [MediaCodec] or
 * [ImageReader], manages [AudioManager] focus, supports `file://`, local paths, `content://`,
 * `http(s)://`, and in-memory [MediaDataSource] streams, and deterministically stops the decode
 * worker and releases all hardware codec/audio/extractor handles on [close].
 */
class RuneMediaPlayer private constructor(
    private val sourceKind: Int,
    private val source: String,
    private val headers: Map<String, String>,
    private val streamHandle: Long,
    private val videoEnabled: Boolean,
    initialMuted: Boolean,
    initialVolume: Float,
    private val wakeHandle: Long,
    private val audioSourceKind: Int = SOURCE_NONE,
    private val audioSource: String = "",
    private val audioHeaders: Map<String, String> = emptyMap(),
    private val audioStreamHandle: Long = 0L,
) {
    private val hasPairedAudio: Boolean = audioSourceKind != SOURCE_NONE
    private val isLiveStream: Boolean = sourceKind == SOURCE_LIVE_STREAM
    private val stateLock = ReentrantLock()
    private val stateChanged = stateLock.newCondition()
    private val closed = AtomicBoolean(false)
    private val resourceLock = Any()
    private val resourcesReleased = AtomicBoolean(false)

    private var activeExtractor: MediaExtractor? = null
    private var activePfd: ParcelFileDescriptor? = null
    private var activeDataSource: Closeable? = null
    private var activeAudioExtractor: MediaExtractor? = null
    private var activeAudioPfd: ParcelFileDescriptor? = null
    private var activeAudioDataSource: Closeable? = null
    private var activeVideoCodec: MediaCodec? = null
    private var activeAudioCodec: MediaCodec? = null
    private var activeImageReader: ImageReader? = null
    private var activeAhbSurface: Surface? = null
    private val audioTrackSlot = RuneAudioTrackSlot<AudioTrack>(
        initialMuted = initialMuted,
        initialVolume = initialVolume,
        applyGain = { track, gain ->
            try {
                track.setVolume(gain)
            } catch (_: Throwable) {
                // Ignore transient state errors during teardown.
            }
        },
        releaseTrack = { track -> safeReleaseAudioTrack(track) },
    )

    @Volatile private var ready = false
    @Volatile private var ended = false
    @Volatile private var seeking = false
    @Volatile private var buffering = false
    @Volatile private var errorMessage: String? = null
    @Volatile private var durationUs: Long = 0L
    @Volatile private var positionUs: Long = 0L
    @Volatile private var videoWidth: Int = 0
    @Volatile private var videoHeight: Int = 0
    @Volatile private var rotationDegrees: Int = 0
    @Volatile private var fps: Float = 0f
    @Volatile private var hasAudioTrack = false
    @Volatile private var videoLegEnded = false
    private var audioTracks: List<RuneAudioTrackEntry> = emptyList()
    private var activeAudioTrackIndex: Int = -1
    private var switchingAudioTrackIndex: Int = -1
    private var pendingAudioTrackIndex: Int = -1
    @Volatile private var colorStandard: Int = 1 // COLOR_STANDARD_BT709
    @Volatile private var colorRange: Int = 2 // COLOR_RANGE_LIMITED
    @Volatile private var colorTransfer: Int = 3 // COLOR_TRANSFER_SDR_VIDEO
    @Volatile private var hdrPeakNits: Int = 0
    @Volatile private var cropLeft: Int = -1
    @Volatile private var cropTop: Int = -1
    @Volatile private var cropRight: Int = -1
    @Volatile private var cropBottom: Int = -1

    @Volatile private var targetRate: Float = 0f
    @Volatile private var muted: Boolean = initialMuted
    @Volatile private var volume: Float = sanitizeAudioVolume(initialVolume)
    @Volatile private var audioFocusState: Long = FOCUS_ACTIVE
    private var resumeRateOnFocusGain: Float = 0f
    @Volatile private var pendingSeekUs: Long = -1L
    @Volatile private var pendingSeekExact: Boolean = true
    @Volatile private var pendingRestart: Boolean = false
    @Volatile private var audioDirty: Boolean = true
    @Volatile private var latestFrame: Array<Any>? = null
    private var playCommandSeq: Long = 0L
    private var streamEpoch: Long = 0L
    private var streamReadInFlight: Boolean = false
    private var streamReadsInFlight: Int = 0
    private var streamReadSeq: Long = 0L
    private var bufferWatchFuture: ScheduledFuture<*>? = null
    private val audioClock = RuneAudioClock()
    private val audioTimestamp = AudioTimestamp()
    private var audioSpeed: Float = 1f

    private var audioManager: AudioManager? = null
    private var focusRequest: Any? = null
    private var hasAudioFocus = false
    private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
        if (closed.get()) return@OnAudioFocusChangeListener
        when (change) {
            AudioManager.AUDIOFOCUS_LOSS -> {
                val shouldNotify = stateLock.withLock {
                    if (closed.get()) {
                        false
                    } else {
                        val wasPlaying = targetRate > 0f && !ended
                        snapshotAudioPositionBeforePauseLocked()
                        resumeRateOnFocusGain = 0f
                        targetRate = 0f
                        buffering = false
                        cancelBufferWatchLocked()
                        if (wasPlaying || audioFocusState == FOCUS_PAUSED_TRANSIENT) {
                            audioFocusState = FOCUS_PAUSED_PERMANENT
                        }
                        audioDirty = true
                        stateChanged.signalAll()
                        wasPlaying
                    }
                }
                abandonAudioFocus()
                if (shouldNotify) {
                    notifyNative()
                }
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                synchronized(resourceLock) {
                    hasAudioFocus = false
                }
                val shouldNotify = stateLock.withLock {
                    if (closed.get()) {
                        false
                    } else if (targetRate > 0f && !ended) {
                        snapshotAudioPositionBeforePauseLocked()
                        resumeRateOnFocusGain = targetRate
                        targetRate = 0f
                        buffering = false
                        cancelBufferWatchLocked()
                        audioFocusState = FOCUS_PAUSED_TRANSIENT
                        audioDirty = true
                        stateChanged.signalAll()
                        true
                    } else {
                        false
                    }
                }
                if (shouldNotify) {
                    notifyNative()
                }
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                stateLock.withLock {
                    if (!closed.get()) {
                        audioTrackSlot.setDuckFactor(0.2f)
                        audioDirty = true
                        stateChanged.signalAll()
                    }
                }
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                synchronized(resourceLock) {
                    if (focusRequest != null && !closed.get() && !resourcesReleased.get()) {
                        hasAudioFocus = true
                    }
                }
                val shouldNotify = stateLock.withLock {
                    if (closed.get()) {
                        false
                    } else {
                        audioTrackSlot.setDuckFactor(1f)
                        audioDirty = true
                        val resumed = if (audioFocusState == FOCUS_PAUSED_TRANSIENT &&
                            resumeRateOnFocusGain > 0f &&
                            !ended
                        ) {
                            targetRate = resumeRateOnFocusGain
                            resumeRateOnFocusGain = 0f
                            audioFocusState = FOCUS_RESUMED
                            if (streamReadInFlight && ready && !buffering) {
                                scheduleBufferWatchLocked(streamReadSeq, -1L, BUFFER_WATCH_GRACE_MS)
                            }
                            true
                        } else {
                            false
                        }
                        stateChanged.signalAll()
                        resumed
                    }
                }
                if (shouldNotify) {
                    notifyNative()
                }
            }
        }
    }

    @Volatile private var hlsEngine: RuneHlsEngine? = null

    private val workerThread: Thread? = if (
        !hasPairedAudio &&
        (sourceKind == SOURCE_FILE_PATH || sourceKind == SOURCE_URI) &&
        RuneHlsEngine.isLikelyHlsUrl(source)
    ) {
        val engine = RuneHlsEngine(
            appContext = appContext,
            sourceKind = sourceKind,
            source = source,
            headers = headers,
            videoEnabled = videoEnabled,
            initialRate = 0f,
            initialMuted = muted,
            initialVolume = volume,
            initialPendingSeekUs = -1L,
            initialPendingSeekExact = true,
            onNotify = { notifyNative() },
        )
        hlsEngine = engine
        engine.start()
        null
    } else {
        Thread(
            { runWorker() },
            "rune-media-player",
        ).apply {
            isDaemon = true
            start()
        }
    }

    fun getStatusLongs(): LongArray {
        hlsEngine?.let { return it.getStatusLongs() }
        return stateLock.withLock {
            val reportedPosUs = if (
                shouldSampleAudioPosition(
                    videoEnabled = videoEnabled,
                    videoLegEnded = videoLegEnded,
                    ready = ready,
                    ended = ended,
                    seeking = seeking,
                    hasPendingSeek = pendingSeekUs >= 0L || pendingRestart,
                    playing = targetRate > 0f,
                )
            ) {
                sampleAudioPositionLocked(playing = true).also { positionUs = it }
            } else {
                positionUs
            }
            var flags = 0L
            if (ready) flags = flags or FLAG_READY
            if (ended) flags = flags or FLAG_ENDED
            if (seeking) flags = flags or FLAG_SEEKING
            if (hasAudioTrack) flags = flags or FLAG_HAS_AUDIO
            if (errorMessage != null) flags = flags or FLAG_HAS_ERROR
            if (buffering && ready && !ended && targetRate > 0f && errorMessage == null) {
                flags = flags or FLAG_BUFFERING
            }
            flags = flags or (audioFocusState shl FOCUS_SHIFT)
            longArrayOf(
                flags,
                durationUs,
                reportedPosUs,
                videoWidth.toLong(),
                videoHeight.toLong(),
                rotationDegrees.toLong(),
                fps.toRawBits().toLong() and 0xFFFF_FFFFL,
            )
        }
    }

    fun getError(): String? {
        hlsEngine?.let { return it.getError() }
        return errorMessage
    }

    fun setRate(rate: Float) {
        val clean = if (rate.isFinite() && rate > 0f) rate.coerceIn(0.01f, 64f) else 0f
        var cancelEpoch = -1L
        val engine = stateLock.withLock {
            if (closed.get()) return
            playCommandSeq += 1L
            if (clean == 0f) {
                snapshotAudioPositionBeforePauseLocked()
                buffering = false
                cancelBufferWatchLocked()
            }
            if (isLiveStream && ended && clean > 0f) {
                return
            }
            targetRate = clean
            resumeRateOnFocusGain = 0f
            audioFocusState = FOCUS_ACTIVE
            if (shouldRestartOnPlayAfterEnd(isLiveStream, ended, clean)) {
                ended = false
                videoLegEnded = false
                pendingSeekUs = 0L
                pendingSeekExact = true
                seeking = true
                positionUs = 0L
                audioClock.reset(0L, System.nanoTime())
                buffering = false
                cancelEpoch = nextStreamCancelEpochLocked()
            } else if (clean > 0f && streamReadInFlight && ready && !ended && !buffering) {
                scheduleBufferWatchLocked(streamReadSeq, -1L, BUFFER_WATCH_GRACE_MS)
            }
            audioDirty = true
            stateChanged.signalAll()
            hlsEngine
        }
        if (engine == null) {
            if (cancelEpoch >= 0L) {
                cancelNativeStreamRead(cancelEpoch)
            }
            if (clean == 0f) {
                abandonAudioFocus()
            }
        }
        engine?.setRate(rate)
    }

    fun setVolume(value: Float) {
        val clean = sanitizeAudioVolume(value)
        val engine = stateLock.withLock {
            if (closed.get()) return
            volume = clean
            // Apply immediately so gain changes do not wait behind a blocking AudioTrack.write.
            audioTrackSlot.setVolume(clean)
            audioDirty = true
            stateChanged.signalAll()
            hlsEngine
        }
        engine?.setVolume(value)
    }

    fun setMuted(value: Boolean) {
        val engine = stateLock.withLock {
            if (closed.get()) return
            muted = value
            audioTrackSlot.setMuted(value)
            audioDirty = true
            stateChanged.signalAll()
            hlsEngine
        }
        engine?.setMuted(value)
    }

    fun seekTo(targetUs: Long, exact: Boolean) {
        if (isLiveStream) return
        val clamped = targetUs.coerceAtLeast(0L)
        var cancelEpoch = -1L
        val engine = stateLock.withLock {
            if (closed.get()) return
            pendingSeekUs = clamped
            pendingSeekExact = exact
            ended = false
            videoLegEnded = false
            seeking = true
            positionUs = clamped
            audioClock.reset(clamped, System.nanoTime())
            buffering = false
            cancelBufferWatchLocked()
            cancelEpoch = nextStreamCancelEpochLocked()
            stateChanged.signalAll()
            hlsEngine
        }
        if (cancelEpoch >= 0L && engine == null) {
            cancelNativeStreamRead(cancelEpoch)
        }
        engine?.seekTo(targetUs, exact)
    }

    fun restart(rate: Float) {
        if (isLiveStream) return
        val clean = if (rate.isFinite() && rate > 0f) rate.coerceIn(0.01f, 64f) else 1f
        var cancelEpoch = -1L
        val engine = stateLock.withLock {
            if (closed.get()) return
            playCommandSeq += 1L
            pendingRestart = true
            pendingSeekUs = 0L
            pendingSeekExact = true
            targetRate = clean
            resumeRateOnFocusGain = 0f
            audioFocusState = FOCUS_ACTIVE
            ended = false
            videoLegEnded = false
            seeking = true
            positionUs = 0L
            audioClock.reset(0L, System.nanoTime())
            buffering = false
            cancelBufferWatchLocked()
            cancelEpoch = nextStreamCancelEpochLocked()
            audioDirty = true
            stateChanged.signalAll()
            hlsEngine
        }
        if (cancelEpoch >= 0L && engine == null) {
            cancelNativeStreamRead(cancelEpoch)
        }
        engine?.restart(rate)
    }

    fun pauseForBackground() {
        val engine = stateLock.withLock {
            if (closed.get()) return
            playCommandSeq += 1L
            snapshotAudioPositionBeforePauseLocked()
            targetRate = 0f
            resumeRateOnFocusGain = 0f
            audioFocusState = FOCUS_ACTIVE
            buffering = false
            cancelBufferWatchLocked()
            audioDirty = true
            stateChanged.signalAll()
            hlsEngine
        }
        if (engine == null) {
            abandonAudioFocus()
        }
        engine?.pauseForBackground()
    }

    fun getAudioTracks(): Array<Any?>? {
        if (hlsEngine != null || hasPairedAudio || isLiveStream || !videoEnabled) return null
        return stateLock.withLock {
            if (closed.get() || hlsEngine != null || !ready || errorMessage != null || audioTracks.isEmpty()) {
                return@withLock null
            }
            val list = audioTracks
            val meta = LongArray(1 + list.size * 3)
            meta[0] = encodeActiveAudioTrack(
                activeAudioTrackIndex,
                switchingAudioTrackIndex,
                pendingAudioTrackIndex,
            )
            val strs = arrayOfNulls<String>(list.size * 3)
            for (i in list.indices) {
                val entry = list[i]
                val base = 1 + i * 3
                meta[base] = entry.index.toLong()
                meta[base + 1] = entry.channels.toLong()
                meta[base + 2] = if (entry.isDefault) 1L else 0L
                val sbase = i * 3
                strs[sbase] = entry.mime
                strs[sbase + 1] = entry.language
                strs[sbase + 2] = entry.label
            }
            arrayOf<Any?>(meta, strs)
        }
    }

    fun getActiveAudioTrack(): Long {
        if (hlsEngine != null || hasPairedAudio || isLiveStream || !videoEnabled) return -1L
        return stateLock.withLock {
            if (closed.get() || hlsEngine != null || !ready || errorMessage != null) {
                -1L
            } else {
                encodeActiveAudioTrack(
                    activeAudioTrackIndex,
                    switchingAudioTrackIndex,
                    pendingAudioTrackIndex,
                )
            }
        }
    }

    fun selectAudioTrack(trackIndex: Int): Boolean {
        if (hlsEngine != null || hasPairedAudio || isLiveStream || !videoEnabled) return false
        return stateLock.withLock {
            if (closed.get() || hlsEngine != null) return@withLock false
            when (
                decideAudioTrackSwitch(
                    tracks = audioTracks,
                    activeIndex = activeAudioTrackIndex,
                    switchingIndex = switchingAudioTrackIndex,
                    pendingIndex = pendingAudioTrackIndex,
                    requestedIndex = trackIndex,
                    ready = ready,
                    hasError = errorMessage != null,
                )
            ) {
                AudioTrackSwitchDecision.REJECT -> false
                AudioTrackSwitchDecision.NO_OP -> true
                AudioTrackSwitchDecision.SWITCH -> {
                    pendingAudioTrackIndex = trackIndex
                    stateChanged.signalAll()
                    true
                }
            }
        }
    }

    fun takeFrame(): Array<Any>? {
        hlsEngine?.let { return it.takeFrame() }
        return stateLock.withLock {
            val f = latestFrame
            latestFrame = null
            f
        }
    }

    fun close() {
        if (!closed.compareAndSet(false, true)) {
            return
        }
        val engine = stateLock.withLock {
            playCommandSeq += 1L
            latestFrame = null
            targetRate = 0f
            pendingAudioTrackIndex = -1
            switchingAudioTrackIndex = -1
            buffering = false
            cancelBufferWatchLocked()
            stateChanged.signalAll()
            val current = hlsEngine
            hlsEngine = null
            current
        }
        cancelNativeStreamRead(Long.MAX_VALUE)
        engine?.close()
        val worker = workerThread
        if (worker != null) {
            worker.interrupt()
            if (Thread.currentThread() !== worker) {
                try {
                    worker.join(1500L)
                } catch (_: InterruptedException) {
                    Thread.currentThread().interrupt()
                }
            }
        }
        // Always release MediaCodec, MediaExtractor, AudioTrack, and ImageReader cleanly even if
        // workerThread.join(1500L) timed out or was interrupted; resourceLock + resourcesReleased
        // guarantees neither close() nor an exiting worker ever double-releases a handle.
        releaseResources()
    }

    private fun handOffToHlsEngine(resolvedSource: String, resolvedHeaders: Map<String, String>) {
        val created = stateLock.withLock {
            if (closed.get()) return
            val seekUs = if (pendingRestart) 0L else pendingSeekUs
            val seekExact = if (pendingRestart) true else pendingSeekExact
            val engine = RuneHlsEngine(
                appContext = appContext,
                sourceKind = sourceKind,
                source = resolvedSource,
                headers = resolvedHeaders,
                videoEnabled = videoEnabled,
                initialRate = targetRate,
                initialMuted = muted,
                initialVolume = volume,
                initialPendingSeekUs = seekUs,
                initialPendingSeekExact = seekExact,
                onNotify = { notifyNative() },
            )
            hlsEngine = engine
            engine
        }
        created.start()
        if (closed.get()) {
            created.close()
        }
    }

    private fun isClosedOrReleased(): Boolean =
        synchronized(resourceLock) { closed.get() || resourcesReleased.get() }

    private fun registerOpenedExtractor(opened: OpenedExtractor): Boolean {
        val accepted = synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                false
            } else {
                activeExtractor = opened.extractor
                activePfd = opened.pfd
                activeDataSource = opened.dataSource
                true
            }
        }
        if (!accepted) {
            try { opened.extractor.release() } catch (_: Throwable) {}
            try { opened.pfd?.close() } catch (_: Throwable) {}
            try { opened.dataSource?.close() } catch (_: Throwable) {}
        }
        return accepted
    }

    private fun registerImageReader(reader: ImageReader): Boolean {
        val accepted = synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                false
            } else {
                activeImageReader = reader
                true
            }
        }
        if (!accepted) {
            try { reader.close() } catch (_: Throwable) {}
        }
        return accepted
    }

    private fun registerAhbSurface(surface: Surface): Boolean {
        val accepted = synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                false
            } else {
                activeAhbSurface = surface
                true
            }
        }
        if (!accepted) {
            try { surface.release() } catch (_: Throwable) {}
        }
        return accepted
    }

    private fun clearAhbSurface(surface: Surface) {
        val owned = synchronized(resourceLock) {
            if (activeAhbSurface === surface) {
                activeAhbSurface = null
                true
            } else {
                false
            }
        }
        if (owned) {
            try { surface.release() } catch (_: Throwable) {}
        }
    }

    private fun clearVideoCodec(codec: MediaCodec) {
        val owned = synchronized(resourceLock) {
            if (activeVideoCodec === codec) {
                activeVideoCodec = null
                true
            } else {
                false
            }
        }
        if (owned) {
            safeReleaseCodec(codec)
        }
    }

    private fun updateCropFromFormat(format: MediaFormat) {
        if (format.containsKey("crop-left") &&
            format.containsKey("crop-top") &&
            format.containsKey("crop-right") &&
            format.containsKey("crop-bottom")
        ) {
            cropLeft = getIntOrDefault(format, "crop-left", -1)
            cropTop = getIntOrDefault(format, "crop-top", -1)
            cropRight = getIntOrDefault(format, "crop-right", -1)
            cropBottom = getIntOrDefault(format, "crop-bottom", -1)
        } else {
            cropLeft = -1
            cropTop = -1
            cropRight = -1
            cropBottom = -1
        }
    }

    private fun acquireAhbFrame(ptsUs: Long): Int {
        if (wakeHandle == 0L || closed.get()) return 0
        return try {
            nativeAhbAcquireFrame(
                wakeHandle,
                ptsUs,
                rotationDegrees,
                colorStandard,
                colorRange,
                colorTransfer,
                hdrPeakNits,
                cropLeft,
                cropTop,
                cropRight,
                cropBottom,
            )
        } catch (_: Throwable) {
            0
        }
    }

    private fun registerVideoCodec(codec: MediaCodec): Boolean {
        val accepted = synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                false
            } else {
                activeVideoCodec = codec
                true
            }
        }
        if (!accepted) {
            safeReleaseCodec(codec)
        }
        return accepted
    }

    private fun registerAudioCodec(codec: MediaCodec): Boolean {
        val accepted = synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                false
            } else {
                activeAudioCodec = codec
                true
            }
        }
        if (!accepted) {
            safeReleaseCodec(codec)
        }
        return accepted
    }

    private fun replaceAudioCodec(next: MediaCodec): Boolean {
        var previous: MediaCodec? = null
        var rejected = false
        synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                rejected = true
            } else {
                previous = activeAudioCodec
                activeAudioCodec = next
            }
        }
        if (previous !== next) {
            safeReleaseCodec(previous)
        }
        if (rejected) {
            safeReleaseCodec(next)
            return false
        }
        return true
    }

    private fun replaceAudioTrack(next: AudioTrack?): AudioTrack? {
        if (isClosedOrReleased()) {
            safeReleaseAudioTrack(next)
            return null
        }
        val installed = audioTrackSlot.replace(next) ?: return null
        if (isClosedOrReleased()) {
            safeReleaseAudioTrack(audioTrackSlot.detachForRelease())
            return null
        }
        return installed
    }

    private fun registerOpenedAudioExtractor(opened: OpenedExtractor): Boolean {
        val accepted = synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                false
            } else {
                activeAudioExtractor = opened.extractor
                activeAudioPfd = opened.pfd
                activeAudioDataSource = opened.dataSource
                true
            }
        }
        if (!accepted) {
            try { opened.extractor.release() } catch (_: Throwable) {}
            try { opened.pfd?.close() } catch (_: Throwable) {}
            try { opened.dataSource?.close() } catch (_: Throwable) {}
        }
        return accepted
    }

    private fun replaceAudioExtractor(next: MediaExtractor): Boolean {
        var previous: MediaExtractor? = null
        var rejected = false
        synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                rejected = true
            } else {
                previous = activeAudioExtractor
                activeAudioExtractor = next
            }
        }
        try { previous?.release() } catch (_: Throwable) {}
        if (rejected) {
            try { next.release() } catch (_: Throwable) {}
            return false
        }
        return true
    }

    private fun releaseResources() {
        val vCodec: MediaCodec?
        val aCodec: MediaCodec?
        val track: AudioTrack?
        val reader: ImageReader?
        val ahbSurface: Surface?
        val ext: MediaExtractor?
        val fd: ParcelFileDescriptor?
        val ds: Closeable?
        val aExt: MediaExtractor?
        val aFd: ParcelFileDescriptor?
        val aDs: Closeable?
        synchronized(resourceLock) {
            if (!resourcesReleased.compareAndSet(false, true)) {
                return
            }
            vCodec = activeVideoCodec
            activeVideoCodec = null
            aCodec = activeAudioCodec
            activeAudioCodec = null
            track = audioTrackSlot.detachForRelease()
            reader = activeImageReader
            activeImageReader = null
            ahbSurface = activeAhbSurface
            activeAhbSurface = null
            ext = activeExtractor
            activeExtractor = null
            fd = activePfd
            activePfd = null
            ds = activeDataSource
            activeDataSource = null
            aExt = activeAudioExtractor
            activeAudioExtractor = null
            aFd = activeAudioPfd
            activeAudioPfd = null
            aDs = activeAudioDataSource
            activeAudioDataSource = null
        }
        abandonAudioFocus()
        safeReleaseCodec(vCodec)
        safeReleaseCodec(aCodec)
        safeReleaseAudioTrack(track)
        try { reader?.close() } catch (_: Throwable) {}
        try { ahbSurface?.release() } catch (_: Throwable) {}
        if (ahbSurface != null && wakeHandle != 0L) {
            try { nativeAhbRelease(wakeHandle) } catch (_: Throwable) {}
        }
        try { ext?.release() } catch (_: Throwable) {}
        try { fd?.close() } catch (_: Throwable) {}
        try { ds?.close() } catch (_: Throwable) {}
        try { aExt?.release() } catch (_: Throwable) {}
        try { aFd?.close() } catch (_: Throwable) {}
        try { aDs?.close() } catch (_: Throwable) {}
    }

    private fun notifyNative() {
        if (!closed.get() && wakeHandle != 0L) {
            try {
                nativeOnEvent(wakeHandle)
            } catch (_: Throwable) {
                // Native host may already be detaching.
            }
        }
    }

    private fun replaceExtractor(next: MediaExtractor): Boolean {
        var previous: MediaExtractor? = null
        var rejected = false
        synchronized(resourceLock) {
            if (resourcesReleased.get() || closed.get()) {
                rejected = true
            } else {
                previous = activeExtractor
                activeExtractor = next
            }
        }
        try { previous?.release() } catch (_: Throwable) {}
        if (rejected) {
            try { next.release() } catch (_: Throwable) {}
            return false
        }
        return true
    }

    private fun activeAudioTrackSnapshot(): AudioTrack? =
        if (closed.get() || resourcesReleased.get()) null else audioTrackSlot.snapshot()

    private fun readPlaybackHeadFrames(track: AudioTrack?): Long {
        if (track == null) return 0L
        return try {
            track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
        } catch (_: Throwable) {
            0L
        }
    }

    private fun sampleAudioPositionLocked(playing: Boolean): Long {
        if (!audioClock.hasWrittenFrames()) return positionUs
        val track = activeAudioTrackSnapshot() ?: return positionUs
        var hasTs = false
        var tsFrame = 0L
        var tsNano = 0L
        val headFrames: Long
        try {
            headFrames = track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
            if (track.getTimestamp(audioTimestamp)) {
                hasTs = true
                tsFrame = audioTimestamp.framePosition
                tsNano = audioTimestamp.nanoTime
            }
        } catch (_: Throwable) {
            return positionUs
        }
        return audioClock.samplePositionUs(
            nowNanoTime = System.nanoTime(),
            playing = playing,
            speed = audioSpeed,
            durationUs = durationUs,
            hasTimestamp = hasTs,
            timestampFramePosition = tsFrame,
            timestampNanoTime = tsNano,
            rawPlaybackHeadFrames = headFrames,
        )
    }

    private fun snapshotAudioPositionBeforePauseLocked() {
        if (
            shouldSampleAudioPosition(
                videoEnabled = videoEnabled,
                videoLegEnded = videoLegEnded,
                ready = ready,
                ended = ended,
                seeking = seeking,
                hasPendingSeek = pendingSeekUs >= 0L || pendingRestart,
                playing = targetRate > 0f,
            )
        ) {
            positionUs = sampleAudioPositionLocked(playing = true)
        }
    }

    private fun nextStreamCancelEpochLocked(): Long {
        // Do not abort initial setDataSource() header reads for a pre-ready seek; close() always
        // cancels directly with Long.MAX_VALUE.
        val hasPrimaryStream = sourceKind == SOURCE_STREAM && streamHandle != 0L
        val hasAudioStream = audioSourceKind == SOURCE_STREAM && audioStreamHandle != 0L
        if (!ready || (!hasPrimaryStream && !hasAudioStream)) return -1L
        streamEpoch += 1L
        return streamEpoch
    }

    private fun cancelNativeStreamRead(epoch: Long) {
        if ((sourceKind == SOURCE_STREAM || sourceKind == SOURCE_LIVE_STREAM) && streamHandle != 0L) {
            try {
                nativeStreamCancel(streamHandle, epoch)
            } catch (_: Throwable) {
                // Native host may already be detaching.
            }
        }
        if (audioSourceKind == SOURCE_STREAM && audioStreamHandle != 0L) {
            try {
                nativeStreamCancel(audioStreamHandle, epoch)
            } catch (_: Throwable) {
                // Native host may already be detaching.
            }
        }
    }

    private fun cancelBufferWatchLocked() {
        bufferWatchFuture?.cancel(false)
        bufferWatchFuture = null
    }

    private fun scheduleBufferWatchLocked(seq: Long, previousLeftFrames: Long, delayMs: Long) {
        cancelBufferWatchLocked()
        if (closed.get() || !ready || ended || targetRate <= 0f || !streamReadInFlight || streamReadSeq != seq) {
            return
        }
        bufferWatchFuture = bufferWatchExecutor.schedule(
            { checkStreamBuffering(seq, previousLeftFrames) },
            delayMs.coerceAtLeast(1L),
            TimeUnit.MILLISECONDS,
        )
    }

    private fun checkStreamBuffering(seq: Long, previousLeftFrames: Long) {
        val headFrames = readPlaybackHeadFrames(activeAudioTrackSnapshot())
        var shouldNotify = false
        stateLock.withLock {
            if (closed.get() || !ready || ended || targetRate <= 0f || !streamReadInFlight || streamReadSeq != seq) {
                bufferWatchFuture = null
                return
            }
            val leftFrames = if (hasAudioTrack) audioClock.remainingFrames(headFrames) else 0L
            if (shouldReportBuffering(hasAudioTrack, leftFrames, previousLeftFrames)) {
                bufferWatchFuture = null
                if (!buffering) {
                    buffering = true
                    shouldNotify = true
                }
            } else {
                val leftMs = audioClock.remainingMillis(headFrames, audioSpeed)
                scheduleBufferWatchLocked(seq, leftFrames, maxOf(leftMs, BUFFER_WATCH_POLL_MS))
            }
        }
        if (shouldNotify) {
            notifyNative()
        }
    }

    private fun onStreamReadStart() {
        val headFrames = readPlaybackHeadFrames(activeAudioTrackSnapshot())
        stateLock.withLock {
            if (closed.get()) return
            streamReadsInFlight += 1
            streamReadInFlight = true
            streamReadSeq += 1L
            if (ready && !ended && targetRate > 0f && !buffering) {
                val leftMs = if (hasAudioTrack) audioClock.remainingMillis(headFrames, audioSpeed) else 0L
                scheduleBufferWatchLocked(streamReadSeq, -1L, maxOf(leftMs, BUFFER_WATCH_GRACE_MS))
            }
        }
    }

    private fun onStreamReadEnd() {
        stateLock.withLock {
            streamReadsInFlight = (streamReadsInFlight - 1).coerceAtLeast(0)
            streamReadInFlight = streamReadsInFlight > 0
            if (!streamReadInFlight) {
                streamReadSeq += 1L
                cancelBufferWatchLocked()
            }
        }
    }

    private fun requestAudioFocusIfNeeded(): AudioFocusOutcome {
        if (closed.get() || resourcesReleased.get()) return AudioFocusOutcome.ABORTED
        if (!hasAudioTrack || muted) return AudioFocusOutcome.GRANTED
        val ctx = appContext ?: return AudioFocusOutcome.GRANTED
        var staleReq: Any? = null
        val am = synchronized(resourceLock) {
            if (closed.get() || resourcesReleased.get()) return AudioFocusOutcome.ABORTED
            if (hasAudioFocus) return AudioFocusOutcome.GRANTED
            staleReq = focusRequest
            focusRequest = null
            audioManager ?: (ctx.getSystemService(Context.AUDIO_SERVICE) as? AudioManager)?.also {
                audioManager = it
            }
        } ?: return AudioFocusOutcome.GRANTED
        if (Build.VERSION.SDK_INT >= 26) {
            (staleReq as? AudioFocusRequest)?.let { old ->
                try {
                    am.abandonAudioFocusRequest(old)
                } catch (_: Throwable) {
                    // Ignore stale focus request teardown errors.
                }
            }
        }
        var req: Any? = null
        val result = try {
            if (Build.VERSION.SDK_INT >= 26) {
                val attrs = AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                    .build()
                val built = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(attrs)
                    .setWillPauseWhenDucked(false)
                    .setOnAudioFocusChangeListener(focusListener)
                    .build()
                req = built
                am.requestAudioFocus(built)
            } else {
                @Suppress("DEPRECATION")
                am.requestAudioFocus(focusListener, AudioManager.STREAM_MUSIC, AudioManager.AUDIOFOCUS_GAIN)
            }
        } catch (_: Throwable) {
            AudioManager.AUDIOFOCUS_REQUEST_FAILED
        }
        val outcome = classifyAudioFocusResult(result, AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        if (outcome == AudioFocusOutcome.GRANTED) {
            val keep = synchronized(resourceLock) {
                if (closed.get() || resourcesReleased.get()) {
                    false
                } else {
                    focusRequest = req
                    hasAudioFocus = true
                    true
                }
            }
            if (!keep) {
                try {
                    if (Build.VERSION.SDK_INT >= 26) {
                        (req as? AudioFocusRequest)?.let { am.abandonAudioFocusRequest(it) }
                    } else {
                        @Suppress("DEPRECATION")
                        am.abandonAudioFocus(focusListener)
                    }
                } catch (_: Throwable) {
                    // Ignore teardown races.
                }
                return AudioFocusOutcome.ABORTED
            }
            return AudioFocusOutcome.GRANTED
        }
        if (Build.VERSION.SDK_INT >= 26 && result == AudioManager.AUDIOFOCUS_REQUEST_DELAYED) {
            try {
                (req as? AudioFocusRequest)?.let { am.abandonAudioFocusRequest(it) }
            } catch (_: Throwable) {
                // Ignore teardown races.
            }
        }
        return AudioFocusOutcome.REFUSED
    }

    private fun abandonAudioFocus() {
        val am: AudioManager?
        val req: Any?
        val hadFocus: Boolean
        synchronized(resourceLock) {
            am = audioManager
            req = focusRequest
            hadFocus = hasAudioFocus
            hasAudioFocus = false
            focusRequest = null
        }
        if (am != null) {
            try {
                if (Build.VERSION.SDK_INT >= 26) {
                    (req as? AudioFocusRequest)?.let { am.abandonAudioFocusRequest(it) }
                } else if (hadFocus) {
                    @Suppress("DEPRECATION")
                    am.abandonAudioFocus(focusListener)
                }
            } catch (_: Throwable) {
                // Ignore teardown races.
            }
        }
    }

    private fun runWorker() {
        var videoCodec: MediaCodec? = null
        var audioCodec: MediaCodec? = null
        var imageReader: ImageReader? = null
        var useAhb = false
        var audioTrack: AudioTrack? = null

        try {
            if (isClosedOrReleased()) return
            if (hasPairedAudio) {
                val primaryHls = (sourceKind == SOURCE_FILE_PATH || sourceKind == SOURCE_URI) &&
                    RuneHlsEngine.isLikelyHlsUrl(source)
                val audioHls = (audioSourceKind == SOURCE_FILE_PATH || audioSourceKind == SOURCE_URI) &&
                    RuneHlsEngine.isLikelyHlsUrl(audioSource)
                if (primaryHls || audioHls) {
                    throw IOException(PAIRED_HLS_ERROR)
                }
            }
            val opened = try {
                openExtractorWithRegistration(
                    sourceKind,
                    source,
                    headers,
                    streamHandle,
                    this,
                ) { registerOpenedExtractor(it) } ?: return
            } catch (ioe: IOException) {
                val sniffed = if (!isClosedOrReleased() &&
                    sourceKind == SOURCE_URI &&
                    RuneHlsEngine.isHttpUrl(source)
                ) {
                    RuneHlsEngine.sniffHlsHttp(source, headers)
                } else {
                    null
                }
                if (sniffed != null) {
                    if (hasPairedAudio) {
                        throw IOException(PAIRED_HLS_ERROR)
                    }
                    handOffToHlsEngine(sniffed.resolvedUrl, sniffed.headers)
                    return
                }
                throw ioe
            }
            if (isClosedOrReleased()) return
            var extractor = opened.extractor
            val streamDataSource = opened.dataSource as? NativeStreamDataSource
            var extractorNeedsReopen = false

            val tracks = selectTracks(extractor, videoEnabled, wantAudio = !hasPairedAudio)
            if (videoEnabled && tracks.videoIndex < 0) {
                throw IOException("no playable video track found")
            }
            if (!hasPairedAudio && tracks.videoIndex < 0 && tracks.audioIndex < 0) {
                throw IOException("no playable audio or video track found")
            }

            var audioExtractor: MediaExtractor? = null
            var audioStreamDataSource: NativeStreamDataSource? = null
            var audioExtractorNeedsReopen = false
            var audioTrackIndex: Int
            val aFmt: MediaFormat?
            val videoDurationUs = tracks.durationUs
            if (hasPairedAudio) {
                val openedAudio = try {
                    openExtractorWithRegistration(
                        audioSourceKind,
                        audioSource,
                        audioHeaders,
                        audioStreamHandle,
                        this,
                    ) { registerOpenedAudioExtractor(it) } ?: return
                } catch (ioe: IOException) {
                    val sniffed = if (!isClosedOrReleased() &&
                        audioSourceKind == SOURCE_URI &&
                        RuneHlsEngine.isHttpUrl(audioSource)
                    ) {
                        RuneHlsEngine.sniffHlsHttp(audioSource, audioHeaders)
                    } else {
                        null
                    }
                    if (sniffed != null) {
                        throw IOException(PAIRED_HLS_ERROR)
                    }
                    throw ioe
                }
                if (isClosedOrReleased()) return
                val pairedTracks = selectTracks(openedAudio.extractor, wantVideo = false, wantAudio = true)
                if (pairedTracks.audioIndex < 0 || pairedTracks.audioFormat == null) {
                    throw IOException("audio source has no playable audio track")
                }
                audioExtractor = openedAudio.extractor
                audioStreamDataSource = openedAudio.dataSource as? NativeStreamDataSource
                audioTrackIndex = pairedTracks.audioIndex
                aFmt = pairedTracks.audioFormat
                durationUs = resolvePairedDurationUs(videoDurationUs, pairedTracks.durationUs)
            } else {
                audioTrackIndex = tracks.audioIndex
                aFmt = tracks.audioFormat
                durationUs = resolveStreamDurationUs(isLiveStream, tracks.durationUs)
            }

            rotationDegrees = tracks.rotationDegrees
            fps = tracks.fps
            hasAudioTrack = audioTrackIndex >= 0
            colorStandard = tracks.colorStandard
            colorRange = tracks.colorRange
            colorTransfer = tracks.colorTransfer

            val vFmt = tracks.videoFormat
            if (tracks.videoIndex >= 0 && vFmt != null) {
                val w = getIntOrDefault(vFmt, MediaFormat.KEY_WIDTH, 0)
                val h = getIntOrDefault(vFmt, MediaFormat.KEY_HEIGHT, 0)
                validateDimensions(w, h)
                videoWidth = w
                videoHeight = h
                val vMime = vFmt.getString(MediaFormat.KEY_MIME)
                    ?: throw IOException("video track missing MIME type")
                hdrPeakNits = readHdrPeakNits(vFmt)
                updateCropFromFormat(vFmt)
                extractor.selectTrack(tracks.videoIndex)
                val ahbSurface = if (Build.VERSION.SDK_INT >= 26 && wakeHandle != 0L) {
                    try { nativeAhbCreateSurface(wakeHandle, w, h) } catch (_: Throwable) { null }
                } else {
                    null
                }
                if (ahbSurface != null) {
                    if (!registerAhbSurface(ahbSurface)) return
                    var candidateCodec: MediaCodec? = null
                    try {
                        val vCodec = MediaCodec.createDecoderByType(vMime)
                        candidateCodec = vCodec
                        if (!registerVideoCodec(vCodec)) return
                        vCodec.configure(vFmt, ahbSurface, null, 0)
                        vCodec.start()
                        videoCodec = vCodec
                        useAhb = true
                    } catch (_: Throwable) {
                        if (isClosedOrReleased()) return
                        if (candidateCodec != null) {
                            clearVideoCodec(candidateCodec)
                        }
                        clearAhbSurface(ahbSurface)
                        try { nativeAhbRelease(wakeHandle) } catch (_: Throwable) {}
                    }
                    if (!useAhb && isClosedOrReleased()) return
                }
                if (!useAhb) {
                    val reader = ImageReader.newInstance(w, h, ImageFormat.YUV_420_888, 3)
                    if (!registerImageReader(reader)) return
                    imageReader = reader
                    val vCodec = MediaCodec.createDecoderByType(vMime)
                    if (!registerVideoCodec(vCodec)) return
                    videoCodec = vCodec
                    vCodec.configure(vFmt, reader.surface, null, 0)
                    vCodec.start()
                }
            }

            if (audioTrackIndex >= 0 && aFmt != null) {
                val aMime = aFmt.getString(MediaFormat.KEY_MIME)
                    ?: throw IOException("audio track missing MIME type")
                (audioExtractor ?: extractor).selectTrack(audioTrackIndex)
                val aCodec = MediaCodec.createDecoderByType(aMime)
                if (!registerAudioCodec(aCodec)) return
                audioCodec = aCodec
                aCodec.configure(aFmt, null, null, 0)
                aCodec.start()
                audioTrack = replaceAudioTrack(buildAudioTrack(aFmt)) ?: return
            }

            stateLock.withLock {
                if (videoEnabled && !hasPairedAudio && !isLiveStream) {
                    audioTracks = tracks.audioTracks
                    activeAudioTrackIndex = audioTrackIndex
                }
                ready = true
            }
            notifyNative()

            var extractorEos = false
            var audioExtractorEos = audioExtractor == null
            var videoInputEos = videoCodec == null
            var audioInputEos = audioCodec == null
            var videoEos = videoCodec == null
            var audioEos = audioCodec == null
            var audioPlaying = false
            var framesWritten = 0L
            var appliedSpeed = 1f
            var clockAnchorWallMs = SystemClock.elapsedRealtime()
            var clockAnchorMediaUs = 0L
            var videoSeekDropUntilUs = -1L
            var audioSeekDropUntilUs = -1L
            var pairedSeekFloorUs = -1L
            var deliveredInitialFrame = videoCodec == null
            val videoInfo = MediaCodec.BufferInfo()
            val audioInfo = MediaCodec.BufferInfo()

            while (!closed.get()) {
                var rateSnapshot = 0f
                var endedSnapshot = false
                var seekingSnapshot = false
                var seekTarget = -1L
                var seekExact = true
                var needAudioSync = false
                var keepFocusForTransientLoss = false
                var cmdSeq = 0L
                var seekEpoch = 0L
                var switchAudioTrack = -1

                stateLock.withLock {
                    if (pendingAudioTrackIndex >= 0) {
                        switchAudioTrack = pendingAudioTrackIndex
                        pendingAudioTrackIndex = -1
                        switchingAudioTrackIndex = switchAudioTrack
                    }
                    if (pendingSeekUs >= 0L || pendingRestart) {
                        seekTarget = if (pendingSeekUs >= 0L) pendingSeekUs else 0L
                        seekExact = pendingSeekExact
                        pendingSeekUs = -1L
                        pendingRestart = false
                        ended = false
                        seekEpoch = streamEpoch
                    }
                    rateSnapshot = targetRate
                    endedSnapshot = ended
                    seekingSnapshot = seeking
                    needAudioSync = audioDirty
                    audioDirty = false
                    keepFocusForTransientLoss = audioFocusState == FOCUS_PAUSED_TRANSIENT
                    cmdSeq = playCommandSeq
                }

                if (switchAudioTrack >= 0 && !hasPairedAudio) {
                    if (switchAudioTrack == audioTrackIndex) {
                        stateLock.withLock {
                            switchingAudioTrackIndex = -1
                        }
                        notifyNative()
                    } else {
                        var newCodec: MediaCodec? = null
                        var newTrack: AudioTrack? = null
                        var prepared = false
                        try {
                            val newFmt = extractor.getTrackFormat(switchAudioTrack)
                            val newMime = newFmt.getString(MediaFormat.KEY_MIME)
                                ?: throw IOException("audio track missing MIME type")
                            val createdCodec = MediaCodec.createDecoderByType(newMime)
                            newCodec = createdCodec
                            createdCodec.configure(newFmt, null, null, 0)
                            createdCodec.start()
                            newTrack = buildAudioTrack(newFmt)
                            prepared = true
                        } catch (_: Throwable) {
                            safeReleaseCodec(newCodec)
                            safeReleaseAudioTrack(newTrack)
                            newCodec = null
                            newTrack = null
                        }
                        val readyCodec = newCodec
                        val readyTrack = newTrack
                        if (prepared && readyCodec != null && readyTrack != null) {
                            val prevIndex = audioTrackIndex
                            var extractorSwitched = false
                            try {
                                if (prevIndex >= 0) extractor.unselectTrack(prevIndex)
                                extractor.selectTrack(switchAudioTrack)
                                extractorSwitched = true
                            } catch (_: Throwable) {
                                try { extractor.unselectTrack(switchAudioTrack) } catch (_: Throwable) {}
                                if (prevIndex >= 0) {
                                    try { extractor.selectTrack(prevIndex) } catch (_: Throwable) {}
                                }
                            }
                            if (extractorSwitched) {
                                val resumeUs = stateLock.withLock {
                                    if (seekTarget >= 0L) {
                                        seekTarget
                                    } else if (audioClock.hasWrittenFrames() && targetRate > 0f && !ended) {
                                        sampleAudioPositionLocked(playing = true)
                                    } else {
                                        positionUs
                                    }
                                }
                                if (!replaceAudioCodec(readyCodec)) {
                                    safeReleaseAudioTrack(readyTrack)
                                    return
                                }
                                val installedTrack = replaceAudioTrack(readyTrack) ?: return
                                audioCodec = readyCodec
                                audioTrack = installedTrack
                                audioTrackIndex = switchAudioTrack
                                audioPlaying = false
                                framesWritten = 0L
                                appliedSpeed = 1f
                                needAudioSync = true
                                val currentEpoch = stateLock.withLock {
                                    audioSpeed = 1f
                                    activeAudioTrackIndex = switchAudioTrack
                                    switchingAudioTrackIndex = -1
                                    audioClock.reset(resumeUs, System.nanoTime())
                                    streamEpoch
                                }
                                if (seekTarget < 0L && !endedSnapshot) {
                                    seekTarget = resumeUs
                                    seekExact = true
                                    seekEpoch = currentEpoch
                                }
                            } else {
                                safeReleaseCodec(readyCodec)
                                safeReleaseAudioTrack(readyTrack)
                                stateLock.withLock {
                                    switchingAudioTrackIndex = -1
                                }
                            }
                        } else {
                            stateLock.withLock {
                                switchingAudioTrackIndex = -1
                            }
                        }
                        notifyNative()
                    }
                }

                if (seekTarget >= 0L) {
                    if (audioPlaying) {
                        audioTrack?.pause()
                        audioPlaying = false
                    }
                    audioTrack?.flush()
                    framesWritten = 0L
                    stateLock.withLock {
                        audioClock.reset(seekTarget, System.nanoTime())
                    }
                    // Flush codecs before seeking so any input buffer dequeued prior to a cancelled
                    // stream read is reclaimed even if this seek is superseded again.
                    videoCodec?.flush()
                    if (useAhb && wakeHandle != 0L) {
                        try { nativeAhbFlush(wakeHandle) } catch (_: Throwable) {}
                    }
                    audioCodec?.flush()
                    val mode = if (seekExact) {
                        MediaExtractor.SEEK_TO_PREVIOUS_SYNC
                    } else {
                        MediaExtractor.SEEK_TO_CLOSEST_SYNC
                    }
                    val videoSeekTarget = if (hasPairedAudio) {
                        clampPairedVideoSeekUs(seekTarget, videoDurationUs)
                    } else {
                        seekTarget
                    }
                    val primarySeek = seekOrReopenExtractor(
                        current = extractor,
                        dataSource = streamDataSource,
                        needsReopen = extractorNeedsReopen,
                        targetUs = videoSeekTarget,
                        legDurationUs = if (hasPairedAudio) videoDurationUs else durationUs,
                        mode = mode,
                        seekEpoch = seekEpoch,
                        videoTrack = tracks.videoIndex,
                        audioTrack = if (hasPairedAudio) -1 else audioTrackIndex,
                        replace = { replaceExtractor(it) },
                    )
                    extractor = primarySeek.extractor
                    extractorNeedsReopen = primarySeek.needsReopen
                    if (primarySeek.aborted) break
                    if (primarySeek.retry) continue

                    val pairedExt = audioExtractor
                    if (pairedExt != null) {
                        val audioSeek = seekOrReopenExtractor(
                            current = pairedExt,
                            dataSource = audioStreamDataSource,
                            needsReopen = audioExtractorNeedsReopen,
                            targetUs = seekTarget,
                            legDurationUs = durationUs,
                            mode = mode,
                            seekEpoch = seekEpoch,
                            videoTrack = -1,
                            audioTrack = audioTrackIndex,
                            replace = { replaceAudioExtractor(it) },
                        )
                        audioExtractor = audioSeek.extractor
                        audioExtractorNeedsReopen = audioSeek.needsReopen
                        if (audioSeek.aborted) break
                        if (audioSeek.retry) continue
                    }
                    extractorEos = false
                    audioExtractorEos = audioExtractor == null
                    videoInputEos = videoCodec == null
                    audioInputEos = audioCodec == null
                    videoEos = videoCodec == null
                    audioEos = audioCodec == null
                    videoLegEnded = false
                    videoSeekDropUntilUs = if (seekExact) videoSeekTarget else -1L
                    audioSeekDropUntilUs = if (seekExact) seekTarget else -1L
                    pairedSeekFloorUs = if (hasPairedAudio && videoSeekTarget < seekTarget) seekTarget else -1L
                    clockAnchorMediaUs = seekTarget
                    clockAnchorWallMs = SystemClock.elapsedRealtime()
                    deliveredInitialFrame = videoCodec == null
                    val seekSuperseded = stateLock.withLock {
                        val waiting = pendingSeekUs >= 0L || pendingRestart
                        if (!waiting) {
                            positionUs = seekTarget
                            audioClock.reset(seekTarget, System.nanoTime())
                            if (videoCodec == null) {
                                seeking = false
                                seekingSnapshot = false
                            }
                        }
                        waiting
                    }
                    if (seekSuperseded) continue
                    if (videoCodec == null) {
                        notifyNative()
                    }
                }

                var isPlaying = rateSnapshot > 0f && !endedSnapshot

                if (needAudioSync || (isPlaying != audioPlaying)) {
                    val track = audioTrack
                    if (track != null) {
                        audioTrackSlot.syncGain()
                        if (isPlaying) {
                            when (requestAudioFocusIfNeeded()) {
                                AudioFocusOutcome.GRANTED -> {
                                    if (appliedSpeed != rateSnapshot) {
                                        applyAudioSpeed(track, rateSnapshot)
                                        appliedSpeed = rateSnapshot
                                        stateLock.withLock {
                                            audioSpeed = rateSnapshot.coerceIn(0.25f, 4.0f)
                                        }
                                    }
                                    if (!audioPlaying) {
                                        track.play()
                                        audioPlaying = true
                                    }
                                }
                                AudioFocusOutcome.ABORTED -> {
                                    if (audioPlaying) {
                                        track.pause()
                                        audioPlaying = false
                                    }
                                    break
                                }
                                AudioFocusOutcome.REFUSED -> {
                                    if (audioPlaying) {
                                        track.pause()
                                        audioPlaying = false
                                    }
                                    isPlaying = false
                                    val shouldNotify = stateLock.withLock {
                                        if (
                                            closed.get() ||
                                            playCommandSeq != cmdSeq ||
                                            muted ||
                                            targetRate <= 0f ||
                                            ended
                                        ) {
                                            false
                                        } else {
                                            snapshotAudioPositionBeforePauseLocked()
                                            resumeRateOnFocusGain = 0f
                                            targetRate = 0f
                                            audioFocusState = FOCUS_PAUSED_PERMANENT
                                            buffering = false
                                            cancelBufferWatchLocked()
                                            true
                                        }
                                    }
                                    if (shouldNotify) {
                                        notifyNative()
                                    }
                                }
                            }
                        } else {
                            if (audioPlaying) {
                                track.pause()
                                audioPlaying = false
                            }
                            if (!keepFocusForTransientLoss) {
                                abandonAudioFocus()
                            }
                        }
                    }
                    clockAnchorMediaUs = positionUs
                    clockAnchorWallMs = SystemClock.elapsedRealtime()
                }

                if (!isPlaying && deliveredInitialFrame && !seekingSnapshot) {
                    var interrupted = false
                    stateLock.withLock {
                        if (!closed.get() && (targetRate <= 0f || ended) && pendingSeekUs < 0L && !pendingRestart && !audioDirty && pendingAudioTrackIndex < 0) {
                            try {
                                stateChanged.await(200L, TimeUnit.MILLISECONDS)
                            } catch (_: InterruptedException) {
                                interrupted = true
                            }
                        }
                    }
                    if (interrupted) break
                    continue
                }

                if (!extractorEos) {
                    val sampleTrack = extractor.sampleTrackIndex
                    if (streamDataSource?.wasReadInterrupted() == true || closed.get()) {
                        continue
                    }
                    if (sampleTrack < 0) {
                        extractorEos = true
                    } else if (sampleTrack == tracks.videoIndex && videoCodec != null && !videoInputEos) {
                        when (feedSample(extractor, videoCodec, streamDataSource)) {
                            FeedResult.INTERRUPTED -> continue
                            FeedResult.INPUT_EOS -> videoInputEos = true
                            FeedResult.INPUT_AND_EXTRACTOR_EOS -> {
                                videoInputEos = true
                                extractorEos = true
                            }
                            FeedResult.OK -> {}
                        }
                    } else if (!hasPairedAudio && sampleTrack == audioTrackIndex && audioCodec != null && !audioInputEos) {
                        when (feedSample(extractor, audioCodec, streamDataSource)) {
                            FeedResult.INTERRUPTED -> continue
                            FeedResult.INPUT_EOS -> audioInputEos = true
                            FeedResult.INPUT_AND_EXTRACTOR_EOS -> {
                                audioInputEos = true
                                extractorEos = true
                            }
                            FeedResult.OK -> {}
                        }
                    } else {
                        extractor.advance()
                        if (streamDataSource?.wasReadInterrupted() == true || closed.get()) {
                            continue
                        }
                    }
                }

                if (streamDataSource?.wasStreamCancelled() == true && !closed.get()) {
                    throw IOException(LIVE_STREAM_CANCELLED_ERROR)
                }

                val pairedAudioExt = audioExtractor
                if (pairedAudioExt != null && isPlaying && !audioExtractorEos) {
                    val sampleTrack = pairedAudioExt.sampleTrackIndex
                    if (audioStreamDataSource?.wasReadInterrupted() == true || closed.get()) {
                        continue
                    }
                    if (sampleTrack < 0) {
                        audioExtractorEos = true
                    } else if (sampleTrack == audioTrackIndex && audioCodec != null && !audioInputEos) {
                        when (feedSample(pairedAudioExt, audioCodec, audioStreamDataSource)) {
                            FeedResult.INTERRUPTED -> continue
                            FeedResult.INPUT_EOS -> audioInputEos = true
                            FeedResult.INPUT_AND_EXTRACTOR_EOS -> {
                                audioInputEos = true
                                audioExtractorEos = true
                            }
                            FeedResult.OK -> {}
                        }
                    } else {
                        pairedAudioExt.advance()
                        if (audioStreamDataSource?.wasReadInterrupted() == true || closed.get()) {
                            continue
                        }
                    }
                }

                if (extractorEos) {
                    if (!videoInputEos) {
                        videoInputEos = queueEos(videoCodec)
                    }
                    if (!hasPairedAudio && !audioInputEos) {
                        audioInputEos = queueEos(audioCodec)
                    }
                }
                if (pairedAudioExt != null && audioExtractorEos && !audioInputEos) {
                    audioInputEos = queueEos(audioCodec)
                }

                if (audioCodec != null && !audioEos && (!hasPairedAudio || isPlaying)) {
                    val outIdx = audioCodec.dequeueOutputBuffer(audioInfo, 2_000L)
                    if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        val newFmt = audioCodec.outputFormat
                        stateLock.withLock {
                            snapshotAudioPositionBeforePauseLocked()
                            audioClock.reset(positionUs, System.nanoTime())
                        }
                        replaceAudioTrack(null)
                        audioTrack = replaceAudioTrack(buildAudioTrack(newFmt))
                        framesWritten = 0L
                        audioPlaying = false
                        appliedSpeed = 1f
                        stateLock.withLock {
                            audioSpeed = 1f
                            audioDirty = true
                        }
                        if (audioTrack == null) break
                    } else if (outIdx >= 0) {
                        val pts = audioInfo.presentationTimeUs.coerceAtLeast(0L)
                        val skipForSeek = audioSeekDropUntilUs >= 0L && pts + 1_000L < audioSeekDropUntilUs
                        if (!skipForSeek && audioSeekDropUntilUs >= 0L) {
                            audioSeekDropUntilUs = -1L
                        }
                        if (audioInfo.size > 0 && !skipForSeek && isPlaying) {
                            val outBuf = audioCodec.getOutputBuffer(outIdx)
                            val track = audioTrack
                            if (outBuf != null && track != null) {
                                outBuf.position(audioInfo.offset)
                                outBuf.limit(audioInfo.offset + audioInfo.size)
                                val pcm = ByteArray(audioInfo.size)
                                outBuf.get(pcm)
                                val wrote = track.write(pcm, 0, pcm.size).coerceAtLeast(0)
                                val bytesPerSample = when (track.audioFormat) {
                                    AudioFormat.ENCODING_PCM_8BIT -> 1
                                    AudioFormat.ENCODING_PCM_FLOAT -> 4
                                    else -> 2
                                }
                                val frameSize = (track.channelCount.coerceAtLeast(1) * bytesPerSample).coerceAtLeast(1)
                                val writtenFrames = (wrote / frameSize).toLong()
                                framesWritten += writtenFrames
                                if (writtenFrames > 0L) {
                                    var clearedBuffering = false
                                    stateLock.withLock {
                                        if (pendingSeekUs < 0L && !pendingRestart) {
                                            audioClock.onFramesWritten(pts, writtenFrames, track.sampleRate)
                                            if (buffering) {
                                                buffering = false
                                                clearedBuffering = true
                                            }
                                        }
                                    }
                                    if (clearedBuffering) {
                                        notifyNative()
                                    }
                                }
                            }
                        }
                        audioCodec.releaseOutputBuffer(outIdx, false)
                        if ((audioInfo.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                            audioEos = true
                        }
                    }
                }

                if (videoCodec != null && !videoEos) {
                    val outIdx = videoCodec.dequeueOutputBuffer(videoInfo, 4_000L)
                    if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        val fmt = videoCodec.outputFormat
                        colorStandard = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_STANDARD, colorStandard)
                        colorRange = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_RANGE, colorRange)
                        colorTransfer = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_TRANSFER, colorTransfer)
                        val fmtPeak = readHdrPeakNits(fmt)
                        if (fmtPeak > 0) {
                            hdrPeakNits = fmtPeak
                        }
                        updateCropFromFormat(fmt)
                    } else if (outIdx >= 0) {
                        val pts = videoInfo.presentationTimeUs.coerceAtLeast(0L)
                        val isEosFrame = (videoInfo.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0
                        val skipForSeek = videoSeekDropUntilUs >= 0L && pts + 1_000L < videoSeekDropUntilUs && !isEosFrame
                        if (skipForSeek) {
                            videoCodec.releaseOutputBuffer(outIdx, false)
                        } else {
                            if (isPlaying && deliveredInitialFrame && !seekingSnapshot) {
                                val audioClockUs = if (hasPairedAudio && audioPlaying && rateSnapshot in 0.25f..4.0f) {
                                    stateLock.withLock {
                                        if (audioClock.hasWrittenFrames()) sampleAudioPositionLocked(playing = true) else -1L
                                    }
                                } else {
                                    -1L
                                }
                                val mediaClockUs = if (audioClockUs >= 0L) {
                                    audioClockUs
                                } else {
                                    val elapsedWallUs = (SystemClock.elapsedRealtime() - clockAnchorWallMs) * 1_000L
                                    clockAnchorMediaUs + (elapsedWallUs * rateSnapshot.toDouble()).toLong()
                                }
                                val aheadUs = pts - mediaClockUs
                                if (aheadUs > 2_000L) {
                                    val sleepMs = ((aheadUs.toDouble() / rateSnapshot.toDouble()) / 1_000.0)
                                        .toLong()
                                        .coerceIn(1L, 100L)
                                    var interrupted = false
                                    stateLock.withLock {
                                        if (!closed.get() && pendingSeekUs < 0L && !pendingRestart && targetRate > 0f) {
                                            try {
                                                stateChanged.await(sleepMs, TimeUnit.MILLISECONDS)
                                            } catch (_: InterruptedException) {
                                                interrupted = true
                                            }
                                        }
                                    }
                                    if (interrupted) {
                                        videoCodec.releaseOutputBuffer(outIdx, false)
                                        break
                                    }
                                }
                            }
                            videoCodec.releaseOutputBuffer(outIdx, true)
                            var deliveredPacket: Array<Any>? = null
                            var delivered = false
                            var ahbError = false
                            if (useAhb) {
                                var ahbStatus = acquireAhbFrame(pts)
                                if (ahbStatus == 0 && (!deliveredInitialFrame || seekingSnapshot)) {
                                    // Some hardware codecs queue to the AImageReader BufferQueue
                                    // asynchronously; briefly retry initial/seek frames so paused
                                    // playback lands promptly without stalling steady-state decode.
                                    var retries = 0
                                    while (ahbStatus == 0 && retries < 5 && !isClosedOrReleased()) {
                                        try {
                                            Thread.sleep(2L)
                                        } catch (_: InterruptedException) {
                                            break
                                        }
                                        ahbStatus = acquireAhbFrame(pts)
                                        retries += 1
                                    }
                                }
                                if (ahbStatus > 0) {
                                    delivered = true
                                } else if (ahbStatus < 0) {
                                    ahbError = true
                                }
                            } else {
                                val image = imageReader?.acquireLatestImage()
                                if (image != null) {
                                    try {
                                        deliveredPacket = extractYuvFramePacket(
                                            image,
                                            rotationDegrees,
                                            pts,
                                            colorStandard,
                                            colorRange,
                                            colorTransfer,
                                        )
                                        delivered = true
                                    } finally {
                                        image.close()
                                    }
                                }
                            }
                            if (delivered) {
                                var clearedSeek = false
                                val superseded = stateLock.withLock {
                                    val waiting = pendingSeekUs >= 0L || pendingRestart
                                    if (!waiting) {
                                        deliveredPacket?.let { latestFrame = it }
                                        val clampedPts = if (hasPairedAudio && durationUs > 0L) {
                                            pts.coerceAtMost(durationUs)
                                        } else {
                                            pts
                                        }
                                        positionUs = if (pairedSeekFloorUs > clampedPts) pairedSeekFloorUs else clampedPts
                                        if (audioCodec == null && buffering) {
                                            buffering = false
                                        }
                                        if (!deliveredInitialFrame || seeking) {
                                            seeking = false
                                            clearedSeek = true
                                        }
                                    }
                                    waiting
                                }
                                if (superseded) {
                                    if (useAhb && wakeHandle != 0L) {
                                        try { nativeAhbFlush(wakeHandle) } catch (_: Throwable) {}
                                    }
                                } else {
                                    if (!deliveredInitialFrame || clearedSeek) {
                                        deliveredInitialFrame = true
                                        videoSeekDropUntilUs = -1L
                                        if (!hasPairedAudio) {
                                            audioSeekDropUntilUs = -1L
                                        }
                                        clockAnchorMediaUs = pts
                                        clockAnchorWallMs = SystemClock.elapsedRealtime()
                                    }
                                    notifyNative()
                                }
                            } else if (ahbError) {
                                notifyNative()
                            }
                        }
                        if (isEosFrame) {
                            videoEos = true
                            if (hasPairedAudio) {
                                var clearedSeekOnEos = false
                                stateLock.withLock {
                                    videoLegEnded = true
                                    if (pendingSeekUs < 0L && !pendingRestart && (!deliveredInitialFrame || seeking)) {
                                        seeking = false
                                        clearedSeekOnEos = true
                                    }
                                }
                                if (clearedSeekOnEos) {
                                    deliveredInitialFrame = true
                                    videoSeekDropUntilUs = -1L
                                    notifyNative()
                                }
                            }
                        }
                    }
                }

                if (isPlaybackEnded(hasPairedAudio, videoEos, audioEos)) {
                    val track = audioTrack
                    if (audioPlaying && track != null) {
                        // pause() drops buffered PCM not yet played; stop() lets the tail drain.
                        val played = track.playbackHeadPosition.toLong() and 0xFFFF_FFFFL
                        val left = (framesWritten - played).coerceAtLeast(0L)
                        track.stop()
                        audioPlaying = false
                        val rate = track.sampleRate.coerceAtLeast(1) * appliedSpeed.coerceIn(0.25f, 4f)
                        var waitNs = ((left * 1_000_000_000.0) / rate).toLong().coerceIn(0L, 2_000_000_000L)
                        var interrupted = false
                        stateLock.withLock {
                            while (waitNs > 0L && !closed.get() && targetRate > 0f &&
                                pendingSeekUs < 0L && !pendingRestart
                            ) {
                                try {
                                    waitNs = stateChanged.awaitNanos(waitNs)
                                } catch (_: InterruptedException) {
                                    interrupted = true
                                    break
                                }
                            }
                        }
                        if (interrupted) {
                            Thread.currentThread().interrupt()
                            break
                        }
                    } else if (audioPlaying) {
                        audioPlaying = false
                    }
                    if (closed.get()) break
                    // Finalize EOS under stateLock so a seek/restart queued since this round
                    // began is never overwritten by the old stream end. Clear targetRate to match
                    // Rust's zeroed rate on EOS so a subsequent paused seek stays silent until an
                    // explicit setRate(> 0) or restart().
                    val overtaken = stateLock.withLock {
                        val waiting = pendingSeekUs >= 0L || pendingRestart
                        if (!waiting) {
                            if (durationUs > 0L) {
                                positionUs = durationUs
                            }
                            targetRate = 0f
                            resumeRateOnFocusGain = 0f
                            audioFocusState = FOCUS_ACTIVE
                            seeking = false
                            buffering = false
                            cancelBufferWatchLocked()
                            ended = true
                        }
                        waiting
                    }
                    if (overtaken) continue
                    deliveredInitialFrame = true
                    abandonAudioFocus()
                    notifyNative()
                }
            }
        } catch (t: Throwable) {
            if (!closed.get()) {
                val msg = t.message?.takeIf { it.isNotBlank() } ?: t.javaClass.simpleName
                stateLock.withLock {
                    errorMessage = msg
                    pendingAudioTrackIndex = -1
                    switchingAudioTrackIndex = -1
                    seeking = false
                    buffering = false
                    cancelBufferWatchLocked()
                }
                notifyNative()
            }
        } finally {
            releaseResources()
        }
    }

    private enum class FeedResult {
        OK,
        INTERRUPTED,
        INPUT_EOS,
        INPUT_AND_EXTRACTOR_EOS,
    }

    private class SeekOutcome(
        val extractor: MediaExtractor,
        val needsReopen: Boolean,
        val retry: Boolean,
        val aborted: Boolean,
    )

    private fun feedSample(
        extractor: MediaExtractor,
        codec: MediaCodec,
        dataSource: NativeStreamDataSource?,
    ): FeedResult {
        val inIdx = codec.dequeueInputBuffer(2_000L)
        if (inIdx < 0) return FeedResult.OK
        val inBuf = codec.getInputBuffer(inIdx)
        val sampleSize = if (inBuf != null) extractor.readSampleData(inBuf, 0) else -1
        if (dataSource?.wasReadInterrupted() == true || closed.get()) {
            return FeedResult.INTERRUPTED
        }
        if (sampleSize < 0) {
            codec.queueInputBuffer(inIdx, 0, 0, 0L, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
            if (inBuf != null) {
                return FeedResult.INPUT_AND_EXTRACTOR_EOS
            }
            extractor.advance()
            return if (dataSource?.wasReadInterrupted() == true || closed.get()) {
                FeedResult.INTERRUPTED
            } else {
                FeedResult.INPUT_EOS
            }
        }
        codec.queueInputBuffer(
            inIdx,
            0,
            sampleSize,
            extractor.sampleTime.coerceAtLeast(0L),
            extractor.sampleFlags,
        )
        extractor.advance()
        return if (dataSource?.wasReadInterrupted() == true || closed.get()) {
            FeedResult.INTERRUPTED
        } else {
            FeedResult.OK
        }
    }

    private fun seekOrReopenExtractor(
        current: MediaExtractor,
        dataSource: NativeStreamDataSource?,
        needsReopen: Boolean,
        targetUs: Long,
        legDurationUs: Long,
        mode: Int,
        seekEpoch: Long,
        videoTrack: Int,
        audioTrack: Int,
        replace: (MediaExtractor) -> Boolean,
    ): SeekOutcome {
        var extractor = current
        var reopen = needsReopen
        val hadInterruptedRead = dataSource?.consumeReadInterrupted() == true
        dataSource?.updateActiveEpoch(seekEpoch)
        if (!reopen) {
            var seekOk = false
            try {
                extractor.seekTo(targetUs, mode)
                seekOk = true
            } catch (t: Throwable) {
                if (dataSource == null || (!hadInterruptedRead && !dataSource.wasReadInterrupted())) {
                    throw t
                }
            }
            if (isClosedOrReleased()) {
                return SeekOutcome(extractor, reopen, retry = false, aborted = true)
            }
            if (dataSource?.wasReadInterrupted() == true) {
                if (!seekOk) reopen = true
                return SeekOutcome(extractor, reopen, retry = true, aborted = false)
            }
            val poisoned = dataSource != null && hadInterruptedRead && (
                !seekOk || (
                    extractor.sampleTrackIndex < 0 &&
                        (legDurationUs <= 0L || targetUs < legDurationUs)
                    )
                )
            if (poisoned) {
                reopen = true
            }
        }
        if (reopen && dataSource != null && Build.VERSION.SDK_INT >= 23) {
            val fresh = MediaExtractor()
            if (!replace(fresh)) {
                return SeekOutcome(extractor, reopen, retry = false, aborted = true)
            }
            extractor = fresh
            try {
                fresh.setDataSource(dataSource)
                if (videoTrack >= 0) fresh.selectTrack(videoTrack)
                if (audioTrack >= 0) fresh.selectTrack(audioTrack)
                fresh.seekTo(targetUs, mode)
                reopen = false
            } catch (t: Throwable) {
                if (isClosedOrReleased()) {
                    return SeekOutcome(extractor, reopen, retry = false, aborted = true)
                }
                if (dataSource.wasReadInterrupted()) {
                    return SeekOutcome(extractor, reopen, retry = true, aborted = false)
                }
                throw t
            }
            if (dataSource.wasReadInterrupted()) {
                return SeekOutcome(extractor, reopen, retry = true, aborted = false)
            }
        }
        return SeekOutcome(extractor, reopen, retry = false, aborted = false)
    }

    private class OpenedExtractor(
        val extractor: MediaExtractor,
        val pfd: ParcelFileDescriptor?,
        val dataSource: Closeable?,
    )

    private class TrackSelection(
        val videoIndex: Int,
        val videoFormat: MediaFormat?,
        val audioIndex: Int,
        val audioFormat: MediaFormat?,
        val audioTracks: List<RuneAudioTrackEntry>,
        val durationUs: Long,
        val rotationDegrees: Int,
        val fps: Float,
        val colorStandard: Int,
        val colorRange: Int,
        val colorTransfer: Int,
    )

    private class NativeStreamDataSource(
        private val handle: Long,
        private val owner: RuneMediaPlayer?,
    ) : MediaDataSource() {
        private val closedFlag = AtomicBoolean(false)
        private val activeEpoch = AtomicLong(0L)
        private val readInterrupted = AtomicBoolean(false)
        private val streamCancelled = AtomicBoolean(false)

        fun updateActiveEpoch(epoch: Long) {
            activeEpoch.set(epoch)
        }

        fun wasReadInterrupted(): Boolean = readInterrupted.get()

        fun wasStreamCancelled(): Boolean = streamCancelled.get()

        fun consumeReadInterrupted(): Boolean = readInterrupted.getAndSet(false)

        override fun getSize(): Long {
            if (closedFlag.get()) return -1L
            return nativeStreamSize(handle)
        }

        override fun readAt(position: Long, buffer: ByteArray, offset: Int, size: Int): Int {
            if (closedFlag.get() || size <= 0) return 0
            val bounded = size.coerceAtMost(buffer.size - offset).coerceAtMost(1024 * 1024)
            if (bounded <= 0) return 0
            val epoch = activeEpoch.get()
            owner?.onStreamReadStart()
            val result = try {
                nativeStreamRead(handle, position, buffer, offset, bounded, epoch)
            } finally {
                owner?.onStreamReadEnd()
            }
            if (result == STREAM_READ_INTERRUPTED) {
                readInterrupted.set(true)
                return -1
            }
            if (result == STREAM_READ_CANCELLED) {
                streamCancelled.set(true)
                throw IOException(LIVE_STREAM_CANCELLED_ERROR)
            }
            return result
        }

        override fun close() {
            if (closedFlag.compareAndSet(false, true)) {
                try {
                    nativeStreamClose(handle)
                } catch (_: Throwable) {
                    // Native side may already have released the stream registry entry.
                }
            }
        }
    }

    companion object {
        private const val SOURCE_NONE = -1
        internal const val SOURCE_FILE_PATH = 0
        internal const val SOURCE_URI = 1
        private const val SOURCE_STREAM = 2
        private const val SOURCE_LIVE_STREAM = 3
        private const val PAIRED_HLS_ERROR =
            "paired video and audio sources (Player::tracks) do not support HLS (.m3u8) on Android"

        internal const val FLAG_READY = 1L shl 0
        internal const val FLAG_ENDED = 1L shl 1
        internal const val FLAG_SEEKING = 1L shl 2
        internal const val FLAG_HAS_AUDIO = 1L shl 3
        internal const val FLAG_HAS_ERROR = 1L shl 4
        internal const val FOCUS_SHIFT = 5
        internal const val FOCUS_ACTIVE = 0L
        internal const val FOCUS_PAUSED_PERMANENT = 1L
        internal const val FOCUS_PAUSED_TRANSIENT = 2L
        internal const val FOCUS_RESUMED = 3L
        internal const val FLAG_BUFFERING = 1L shl 7

        private const val STREAM_READ_INTERRUPTED = -2
        private const val STREAM_READ_CANCELLED = -3
        private const val LIVE_STREAM_CANCELLED_ERROR = "live media stream was cancelled"
        private const val BUFFER_WATCH_GRACE_MS = 50L
        private const val BUFFER_WATCH_POLL_MS = 25L

        private val bufferWatchExecutor: ScheduledThreadPoolExecutor by lazy {
            ScheduledThreadPoolExecutor(1) { runnable ->
                Thread(runnable, "rune-media-buffer-watch").apply {
                    isDaemon = true
                }
            }.apply {
                setRemoveOnCancelPolicy(true)
            }
        }

        private const val MAX_VIDEO_DIM = 16384
        private const val MAX_FRAME_PIXELS = 33_554_432L
        private const val MAX_PLANE_BYTES = 67_108_864

        @Volatile
        private var appContext: Context? = null

        @JvmStatic
        fun init(context: Context) {
            appContext = context.applicationContext
        }

        @JvmStatic
        fun open(
            sourceKind: Int,
            source: String,
            headerKeys: Array<String>,
            headerValues: Array<String>,
            streamHandle: Long,
            videoEnabled: Boolean,
            muted: Boolean,
            volume: Float,
            wakeHandle: Long,
        ): RuneMediaPlayer {
            return RuneMediaPlayer(
                sourceKind = sourceKind,
                source = source,
                headers = buildHeaderMap(headerKeys, headerValues),
                streamHandle = streamHandle,
                videoEnabled = videoEnabled,
                initialMuted = muted,
                initialVolume = volume,
                wakeHandle = wakeHandle,
            )
        }

        @JvmStatic
        fun openPaired(
            sourceKind: Int,
            source: String,
            headerKeys: Array<String>,
            headerValues: Array<String>,
            streamHandle: Long,
            audioSourceKind: Int,
            audioSource: String,
            audioHeaderKeys: Array<String>,
            audioHeaderValues: Array<String>,
            audioStreamHandle: Long,
            videoEnabled: Boolean,
            muted: Boolean,
            volume: Float,
            wakeHandle: Long,
        ): RuneMediaPlayer {
            return RuneMediaPlayer(
                sourceKind = sourceKind,
                source = source,
                headers = buildHeaderMap(headerKeys, headerValues),
                streamHandle = streamHandle,
                videoEnabled = videoEnabled,
                initialMuted = muted,
                initialVolume = volume,
                wakeHandle = wakeHandle,
                audioSourceKind = audioSourceKind,
                audioSource = audioSource,
                audioHeaders = buildHeaderMap(audioHeaderKeys, audioHeaderValues),
                audioStreamHandle = audioStreamHandle,
            )
        }

        @JvmStatic
        fun probeMetadata(
            sourceKind: Int,
            source: String,
            headerKeys: Array<String>,
            headerValues: Array<String>,
            streamHandle: Long,
            videoEnabled: Boolean,
        ): LongArray {
            val headerMap = buildHeaderMap(headerKeys, headerValues)
            if ((sourceKind == SOURCE_FILE_PATH || sourceKind == SOURCE_URI) &&
                RuneHlsEngine.isLikelyHlsUrl(source)
            ) {
                return RuneHlsEngine.probeMetadata(appContext, sourceKind, source, headerMap, videoEnabled)
            }
            val opened = try {
                openExtractor(sourceKind, source, headerMap, streamHandle)
            } catch (ioe: IOException) {
                val sniffed = if (sourceKind == SOURCE_URI && RuneHlsEngine.isHttpUrl(source)) {
                    RuneHlsEngine.sniffHlsHttp(source, headerMap)
                } else {
                    null
                }
                if (sniffed != null) {
                    return RuneHlsEngine.probeMetadata(
                        appContext,
                        sourceKind,
                        sniffed.resolvedUrl,
                        sniffed.headers,
                        videoEnabled,
                    )
                }
                throw ioe
            }
            try {
                val tracks = selectTracks(opened.extractor, videoEnabled)
                if (tracks.videoIndex < 0 && tracks.audioIndex < 0) {
                    throw IOException("no playable audio or video track found")
                }
                var width = 0
                var height = 0
                val vFmt = tracks.videoFormat
                if (vFmt != null) {
                    width = getIntOrDefault(vFmt, MediaFormat.KEY_WIDTH, 0)
                    height = getIntOrDefault(vFmt, MediaFormat.KEY_HEIGHT, 0)
                    validateDimensions(width, height)
                }
                var flags = FLAG_READY
                if (tracks.audioIndex >= 0) flags = flags or FLAG_HAS_AUDIO
                return longArrayOf(
                    flags,
                    tracks.durationUs,
                    0L,
                    width.toLong(),
                    height.toLong(),
                    tracks.rotationDegrees.toLong(),
                    tracks.fps.toRawBits().toLong() and 0xFFFF_FFFFL,
                )
            } finally {
                try { opened.extractor.release() } catch (_: Throwable) {}
                try { opened.pfd?.close() } catch (_: Throwable) {}
                try { opened.dataSource?.close() } catch (_: Throwable) {}
            }
        }

        @JvmStatic
        fun decodeStill(
            sourceKind: Int,
            source: String,
            headerKeys: Array<String>,
            headerValues: Array<String>,
            streamHandle: Long,
            atUs: Long,
        ): Array<Any>? {
            val headerMap = buildHeaderMap(headerKeys, headerValues)
            if ((sourceKind == SOURCE_FILE_PATH || sourceKind == SOURCE_URI) &&
                RuneHlsEngine.isLikelyHlsUrl(source)
            ) {
                return RuneHlsEngine.decodeStill(appContext, sourceKind, source, headerMap, atUs)
            }
            val opened = try {
                openExtractor(sourceKind, source, headerMap, streamHandle)
            } catch (ioe: IOException) {
                val sniffed = if (sourceKind == SOURCE_URI && RuneHlsEngine.isHttpUrl(source)) {
                    RuneHlsEngine.sniffHlsHttp(source, headerMap)
                } else {
                    null
                }
                if (sniffed != null) {
                    return RuneHlsEngine.decodeStill(
                        appContext,
                        sourceKind,
                        sniffed.resolvedUrl,
                        sniffed.headers,
                        atUs,
                    )
                }
                throw ioe
            }
            var videoCodec: MediaCodec? = null
            var reader: ImageReader? = null
            try {
                val tracks = selectTracks(opened.extractor, true)
                val vFmt = tracks.videoFormat
                if (tracks.videoIndex < 0 || vFmt == null) {
                    throw IOException("no playable video track found")
                }
                val w = getIntOrDefault(vFmt, MediaFormat.KEY_WIDTH, 0)
                val h = getIntOrDefault(vFmt, MediaFormat.KEY_HEIGHT, 0)
                validateDimensions(w, h)
                val vMime = vFmt.getString(MediaFormat.KEY_MIME)
                    ?: throw IOException("video track missing MIME type")
                opened.extractor.selectTrack(tracks.videoIndex)
                val targetUs = atUs.coerceAtLeast(0L)
                if (targetUs > 0L) {
                    opened.extractor.seekTo(targetUs, MediaExtractor.SEEK_TO_PREVIOUS_SYNC)
                }
                reader = ImageReader.newInstance(w, h, ImageFormat.YUV_420_888, 2)
                videoCodec = MediaCodec.createDecoderByType(vMime)
                videoCodec.configure(vFmt, reader.surface, null, 0)
                videoCodec.start()

                val info = MediaCodec.BufferInfo()
                var inputDone = false
                var colorStd = tracks.colorStandard
                var colorRng = tracks.colorRange
                var colorXfer = tracks.colorTransfer
                var lastPacket: Array<Any>? = null
                var iterations = 0

                while (iterations < 600) {
                    iterations++
                    if (!inputDone) {
                        val inIdx = videoCodec.dequeueInputBuffer(5_000L)
                        if (inIdx >= 0) {
                            val buf = videoCodec.getInputBuffer(inIdx)
                            val size = if (buf != null) opened.extractor.readSampleData(buf, 0) else -1
                            if (size < 0) {
                                videoCodec.queueInputBuffer(
                                    inIdx,
                                    0,
                                    0,
                                    0L,
                                    MediaCodec.BUFFER_FLAG_END_OF_STREAM,
                                )
                                inputDone = true
                            } else {
                                videoCodec.queueInputBuffer(
                                    inIdx,
                                    0,
                                    size,
                                    opened.extractor.sampleTime.coerceAtLeast(0L),
                                    opened.extractor.sampleFlags,
                                )
                                opened.extractor.advance()
                            }
                        }
                    }
                    val outIdx = videoCodec.dequeueOutputBuffer(info, 5_000L)
                    if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        val fmt = videoCodec.outputFormat
                        colorStd = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_STANDARD, colorStd)
                        colorRng = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_RANGE, colorRng)
                        colorXfer = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_TRANSFER, colorXfer)
                    } else if (outIdx >= 0) {
                        val pts = info.presentationTimeUs.coerceAtLeast(0L)
                        val isEos = (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0
                        val reached = pts + 1_000L >= targetUs || isEos
                        videoCodec.releaseOutputBuffer(outIdx, reached)
                        if (reached) {
                            val image = reader.acquireLatestImage()
                            if (image != null) {
                                try {
                                    lastPacket = extractYuvFramePacket(
                                        image,
                                        tracks.rotationDegrees,
                                        pts,
                                        colorStd,
                                        colorRng,
                                        colorXfer,
                                    )
                                } finally {
                                    image.close()
                                }
                                break
                            }
                        }
                        if (isEos) break
                    }
                }
                return lastPacket
            } finally {
                safeReleaseCodec(videoCodec)
                try { reader?.close() } catch (_: Throwable) {}
                try { opened.extractor.release() } catch (_: Throwable) {}
                try { opened.pfd?.close() } catch (_: Throwable) {}
                try { opened.dataSource?.close() } catch (_: Throwable) {}
            }
        }

        private fun buildHeaderMap(keys: Array<String>, values: Array<String>): Map<String, String> {
            val count = minOf(keys.size, values.size)
            if (count == 0) return emptyMap()
            val map = LinkedHashMap<String, String>(count)
            for (i in 0 until count) {
                map[keys[i]] = values[i]
            }
            return map
        }

        private fun openExtractor(
            sourceKind: Int,
            source: String,
            headers: Map<String, String>,
            streamHandle: Long,
        ): OpenedExtractor =
            openExtractorWithRegistration(sourceKind, source, headers, streamHandle, null, null)
                ?: throw IOException("media extractor initialization aborted")

        private fun openExtractorWithRegistration(
            sourceKind: Int,
            source: String,
            headers: Map<String, String>,
            streamHandle: Long,
            streamOwner: RuneMediaPlayer?,
            registerBeforeSetDataSource: ((OpenedExtractor) -> Boolean)?,
        ): OpenedExtractor? {
            var extractor: MediaExtractor? = null
            var pfd: ParcelFileDescriptor? = null
            var dataSource: Closeable? = null
            var registered = false
            try {
                var isHttp = false
                when (sourceKind) {
                    SOURCE_FILE_PATH -> {
                        val file = File(source)
                        if (!file.isFile) {
                            throw IOException("no such file: $source")
                        }
                        pfd = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
                    }
                    SOURCE_URI -> {
                        val uri = Uri.parse(source)
                        when (uri.scheme?.lowercase(Locale.ROOT)) {
                            "content" -> {
                                val ctx = appContext
                                    ?: throw IOException("Android Context is unavailable for content:// URI")
                                pfd = ctx.contentResolver.openFileDescriptor(uri, "r")
                                    ?: throw IOException("ContentResolver returned null descriptor")
                            }
                            "file" -> {
                                val host = uri.host
                                if (!host.isNullOrEmpty() && !host.equals("localhost", ignoreCase = true)) {
                                    throw IOException("unsupported remote file:// host")
                                }
                                val path = uri.path ?: throw IOException("file:// URI has no path")
                                pfd = ParcelFileDescriptor.open(File(path), ParcelFileDescriptor.MODE_READ_ONLY)
                            }
                            "http", "https" -> {
                                isHttp = true
                            }
                            else -> throw IOException("unsupported media URI scheme")
                        }
                    }
                    SOURCE_STREAM, SOURCE_LIVE_STREAM -> {
                        if (Build.VERSION.SDK_INT < 23) {
                            throw IOException("in-memory media streams require Android 6.0 (API 23) or newer")
                        }
                        if (streamHandle == 0L) {
                            throw IOException("invalid native media stream handle")
                        }
                        dataSource = NativeStreamDataSource(streamHandle, streamOwner)
                    }
                    else -> throw IOException("unknown media source kind: $sourceKind")
                }

                val createdExtractor = MediaExtractor()
                extractor = createdExtractor
                val opened = OpenedExtractor(createdExtractor, pfd, dataSource)
                if (registerBeforeSetDataSource != null) {
                    if (!registerBeforeSetDataSource(opened)) {
                        // Registration callback already released opened handles on rejection.
                        return null
                    }
                    registered = true
                }

                val localPfd = opened.pfd
                val localDataSource = opened.dataSource
                when {
                    localPfd != null -> createdExtractor.setDataSource(localPfd.fileDescriptor)
                    isHttp -> createdExtractor.setDataSource(source, headers)
                    localDataSource != null && Build.VERSION.SDK_INT >= 23 -> createdExtractor.setDataSource(localDataSource as MediaDataSource)
                    else -> throw IOException("no media data source configured")
                }
                return opened
            } catch (t: Throwable) {
                if (!registered) {
                    try { extractor?.release() } catch (_: Throwable) {}
                    try { pfd?.close() } catch (_: Throwable) {}
                    try { dataSource?.close() } catch (_: Throwable) {}
                }
                throw t
            }
        }

        private fun selectTracks(
            extractor: MediaExtractor,
            wantVideo: Boolean,
            wantAudio: Boolean = true,
        ): TrackSelection {
            var videoIndex = -1
            var videoFormat: MediaFormat? = null
            val audioEntries = ArrayList<RuneAudioTrackEntry>()
            val audioFormats = HashMap<Int, MediaFormat>()
            var durationUs = 0L
            var rotation = 0
            var fps = 0f
            var colorStd = 1
            var colorRng = 2
            var colorXfer = 3

            val count = extractor.trackCount
            for (i in 0 until count) {
                val fmt = extractor.getTrackFormat(i)
                val mime = fmt.getString(MediaFormat.KEY_MIME) ?: continue
                val isVideo = mime.startsWith("video/")
                val isAudio = mime.startsWith("audio/")
                if (((wantVideo && isVideo) || (wantAudio && isAudio)) && fmt.containsKey(MediaFormat.KEY_DURATION)) {
                    val d = try { fmt.getLong(MediaFormat.KEY_DURATION) } catch (_: Throwable) { 0L }
                    if (d > durationUs) durationUs = d
                }
                if (wantVideo && videoIndex < 0 && isVideo) {
                    videoIndex = i
                    videoFormat = fmt
                    rotation = getIntOrDefault(fmt, MediaFormat.KEY_ROTATION, 0)
                    fps = readFrameRate(fmt)
                    colorStd = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_STANDARD, 1)
                    colorRng = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_RANGE, 2)
                    colorXfer = getIntOrDefault(fmt, MediaFormat.KEY_COLOR_TRANSFER, 3)
                } else if (wantAudio && isAudio) {
                    audioFormats[i] = fmt
                    audioEntries.add(
                        RuneAudioTrackEntry(
                            index = i,
                            mime = mime,
                            language = getStringOrNull(fmt, MediaFormat.KEY_LANGUAGE),
                            label = getStringOrNull(fmt, "track-name") ?: getStringOrNull(fmt, "title"),
                            channels = getIntOrDefault(fmt, MediaFormat.KEY_CHANNEL_COUNT, 0),
                            isDefault = getIntOrDefault(fmt, MediaFormat.KEY_IS_DEFAULT, 0) != 0,
                        ),
                    )
                }
            }

            val audioIndex = pickInitialAudioTrackIndex(audioEntries)
            val audioFormat = if (audioIndex >= 0) audioFormats[audioIndex] else null

            return TrackSelection(
                videoIndex = videoIndex,
                videoFormat = videoFormat,
                audioIndex = audioIndex,
                audioFormat = audioFormat,
                audioTracks = audioEntries,
                durationUs = durationUs,
                rotationDegrees = rotation,
                fps = fps,
                colorStandard = colorStd,
                colorRange = colorRng,
                colorTransfer = colorXfer,
            )
        }

        internal fun validateDimensions(width: Int, height: Int) {
            if (width <= 0 || height <= 0 || width > MAX_VIDEO_DIM || height > MAX_VIDEO_DIM) {
                throw IllegalArgumentException("video dimensions ${width}x${height} exceed limit")
            }
            val pixels = width.toLong() * height.toLong()
            if (pixels > MAX_FRAME_PIXELS) {
                throw IllegalArgumentException("video frame ${width}x${height} exceeds pixel limit")
            }
        }

        private fun buildAudioTrack(format: MediaFormat): AudioTrack {
            val sampleRate = getIntOrDefault(format, MediaFormat.KEY_SAMPLE_RATE, 48_000)
                .coerceIn(4_000, 384_000)
            val channels = getIntOrDefault(format, MediaFormat.KEY_CHANNEL_COUNT, 2)
                .coerceIn(1, 8)
            val encoding = getIntOrDefault(
                format,
                MediaFormat.KEY_PCM_ENCODING,
                AudioFormat.ENCODING_PCM_16BIT,
            )
            val pcmEncoding = when (encoding) {
                AudioFormat.ENCODING_PCM_8BIT,
                AudioFormat.ENCODING_PCM_16BIT,
                AudioFormat.ENCODING_PCM_FLOAT,
                -> encoding
                else -> AudioFormat.ENCODING_PCM_16BIT
            }
            val channelMask = when (channels) {
                1 -> AudioFormat.CHANNEL_OUT_MONO
                2 -> AudioFormat.CHANNEL_OUT_STEREO
                4 -> AudioFormat.CHANNEL_OUT_QUAD
                6 -> AudioFormat.CHANNEL_OUT_5POINT1
                8 -> AudioFormat.CHANNEL_OUT_7POINT1_SURROUND
                else -> AudioFormat.CHANNEL_OUT_STEREO
            }
            val minBuf = AudioTrack.getMinBufferSize(sampleRate, channelMask, pcmEncoding)
            val bufferBytes = if (minBuf > 0) maxOf(minBuf * 2, 4096) else 16384
            val attrs = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                .build()
            val audioFormat = AudioFormat.Builder()
                .setSampleRate(sampleRate)
                .setEncoding(pcmEncoding)
                .setChannelMask(channelMask)
                .build()
            if (Build.VERSION.SDK_INT >= 23) {
                return AudioTrack.Builder()
                    .setAudioAttributes(attrs)
                    .setAudioFormat(audioFormat)
                    .setBufferSizeInBytes(bufferBytes)
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .build()
            }
            return AudioTrack(
                attrs,
                audioFormat,
                bufferBytes,
                AudioTrack.MODE_STREAM,
                AudioManager.AUDIO_SESSION_ID_GENERATE,
            )
        }

        private fun applyAudioSpeed(track: AudioTrack, speed: Float) {
            if (Build.VERSION.SDK_INT < 23) return
            try {
                val params = PlaybackParams().setSpeed(speed.coerceIn(0.25f, 4.0f))
                track.playbackParams = params
            } catch (_: Throwable) {
                // Some devices reject extreme AudioTrack speeds; keep audio running cleanly.
            }
        }

        internal fun extractYuvFramePacket(
            image: Image,
            rotationDegrees: Int,
            ptsUs: Long,
            colorStandard: Int,
            colorRange: Int,
            colorTransfer: Int,
        ): Array<Any> {
            val w = image.width
            val h = image.height
            validateDimensions(w, h)
            val planes = image.planes
            if (planes.size < 3) {
                throw IOException("YUV_420_888 image missing chroma planes")
            }
            val yPlane = planes[0]
            val uPlane = planes[1]
            val vPlane = planes[2]
            val yBytes = readBoundedPlane(yPlane)
            val uBytes = readBoundedPlane(uPlane)
            val vBytes = readBoundedPlane(vPlane)
            val meta = longArrayOf(
                w.toLong(),
                h.toLong(),
                rotationDegrees.toLong(),
                ptsUs,
                colorStandard.toLong(),
                colorRange.toLong(),
                colorTransfer.toLong(),
                yPlane.rowStride.toLong(),
                uPlane.rowStride.toLong(),
                uPlane.pixelStride.toLong(),
                vPlane.rowStride.toLong(),
                vPlane.pixelStride.toLong(),
            )
            return arrayOf<Any>(meta, yBytes, uBytes, vBytes)
        }

        private fun readBoundedPlane(plane: Image.Plane): ByteArray {
            val buf = plane.buffer
            val remaining = buf.remaining()
            if (remaining < 0 || remaining > MAX_PLANE_BYTES) {
                throw IOException("video plane buffer size ($remaining) exceeds limit")
            }
            val out = ByteArray(remaining)
            buf.get(out)
            return out
        }

        private fun queueEos(codec: MediaCodec?): Boolean {
            if (codec == null) return true
            val idx = codec.dequeueInputBuffer(5_000L)
            if (idx < 0) return false
            codec.queueInputBuffer(idx, 0, 0, 0L, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
            return true
        }

        private fun safeReleaseCodec(codec: MediaCodec?) {
            if (codec == null) return
            try { codec.stop() } catch (_: Throwable) {}
            try { codec.release() } catch (_: Throwable) {}
        }

        private fun safeReleaseAudioTrack(track: AudioTrack?) {
            if (track == null) return
            try { track.pause() } catch (_: Throwable) {}
            try { track.flush() } catch (_: Throwable) {}
            try { track.release() } catch (_: Throwable) {}
        }

        private fun getStringOrNull(format: MediaFormat, key: String): String? {
            if (!format.containsKey(key)) return null
            return try {
                format.getString(key)
            } catch (_: Throwable) {
                null
            }
        }

        private fun getIntOrDefault(format: MediaFormat, key: String, default: Int): Int {
            if (!format.containsKey(key)) return default
            return try {
                format.getInteger(key)
            } catch (_: Throwable) {
                default
            }
        }

        private fun readFrameRate(format: MediaFormat): Float {
            if (!format.containsKey(MediaFormat.KEY_FRAME_RATE)) return 0f
            return try {
                format.getFloat(MediaFormat.KEY_FRAME_RATE)
            } catch (_: Throwable) {
                try {
                    format.getInteger(MediaFormat.KEY_FRAME_RATE).toFloat()
                } catch (_: Throwable) {
                    0f
                }
            }
        }

        @JvmStatic
        private external fun nativeOnEvent(wakeHandle: Long)

        @JvmStatic
        private external fun nativeStreamSize(streamHandle: Long): Long

        @JvmStatic
        private external fun nativeStreamRead(
            streamHandle: Long,
            position: Long,
            buffer: ByteArray,
            offset: Int,
            size: Int,
            epoch: Long,
        ): Int

        @JvmStatic
        private external fun nativeStreamCancel(streamHandle: Long, epoch: Long)

        @JvmStatic
        private external fun nativeStreamClose(streamHandle: Long)

        private const val KEY_HDR_STATIC_INFO = "hdr-static-info"

        /**
         * Reads CTA-861.3 Static Metadata Descriptor Type 1 peak luminance (in cd/m^2) from
         * `MediaFormat`'s 25-byte `hdr-static-info` buffer, preferring MaxCLL over max mastering
         * display luminance. Returns 0 when absent or malformed.
         */
        private fun readHdrPeakNits(format: MediaFormat): Int {
            if (!format.containsKey(KEY_HDR_STATIC_INFO)) return 0
            return try {
                val buf = format.getByteBuffer(KEY_HDR_STATIC_INFO)?.duplicate() ?: return 0
                if (buf.remaining() < 25) return 0
                buf.order(ByteOrder.LITTLE_ENDIAN)
                val base = buf.position()
                if ((buf.get(base).toInt() and 0xFF) != 0) return 0
                val maxMastering = buf.getShort(base + 17).toInt() and 0xFFFF
                val maxCll = buf.getShort(base + 21).toInt() and 0xFFFF
                if (maxCll > 0) maxCll else maxMastering
            } catch (_: Throwable) {
                0
            }
        }

        @JvmStatic
        private external fun nativeAhbCreateSurface(wakeHandle: Long, width: Int, height: Int): Surface?

        @JvmStatic
        private external fun nativeAhbAcquireFrame(
            wakeHandle: Long,
            ptsUs: Long,
            rotationDegrees: Int,
            colorStandard: Int,
            colorRange: Int,
            colorTransfer: Int,
            hdrPeakNits: Int,
            cropLeft: Int,
            cropTop: Int,
            cropRight: Int,
            cropBottom: Int,
        ): Int

        @JvmStatic
        private external fun nativeAhbFlush(wakeHandle: Long)

        @JvmStatic
        private external fun nativeAhbRelease(wakeHandle: Long)
    }
}